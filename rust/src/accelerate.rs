//! 本机分时统计与有界 Range 工作队列。每个分片同时只有一个写入者。
use super::*;
use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::path::Path;

pub fn peak() -> bool {
    #[cfg(windows)]
    let hour = unsafe {
        let mut time = windows_sys::Win32::Foundation::SYSTEMTIME::default();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut time);
        time.wHour as i32
    };
    #[cfg(unix)]
    let hour = unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut local: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut local).is_null() {
            return false;
        }
        local.tm_hour
    };
    #[cfg(not(any(windows, unix)))]
    let hour = 0;
    (19..24).contains(&hour)
}

fn key(prefix: &str, night: bool) -> String {
    format!("{}|{}", if night { "evening" } else { "day" }, prefix)
}

// 每条实际线路单独记账，测速与真实传输不混用。新样本占 35%，7 天后逐渐回到现场测速。
pub fn score(prefix: &str, live: f64, night: bool) -> f64 {
    let table = stats();
    let Some(s) = table.get(&key(prefix, night)) else {
        return live;
    };
    let weight = 0.6 * 0.5f64.powf(now_secs().saturating_sub(s.last) as f64 / 604800.0);
    let speed = if s.ok == 0 { 0.0 } else { s.sum / s.ok as f64 };
    let reliable = (s.ok as f64 + 1.0) / (s.ok as f64 + s.fail as f64 + 1.0);
    let latency = 1.0 + s.first_ms.min(15000) as f64 / 30000.0;
    live * (1.0 - weight) + speed * reliable * weight / latency
}

#[derive(Default)]
struct Sample {
    bytes: u64,
    seconds: f64,
    failures: u32,
    first_ms: u64,
    successes: u32,
}
fn learn(data: HashMap<String, Sample>, night: bool) {
    if cfg!(test) || data.is_empty() {
        return;
    }
    let mut table = stats();
    for (name, sample) in data {
        let s = table.entry(key(&name, night)).or_default();
        if sample.successes > 0 {
            let speed = sample.bytes as f64 / sample.seconds.max(0.05);
            let blended = if s.ok == 0 {
                speed
            } else {
                0.65 * s.sum / s.ok as f64 + 0.35 * speed
            };
            s.ok = (s.ok + 1).min(30);
            s.sum = blended * s.ok as f64;
            s.fail = s.fail.saturating_sub(1);
            s.first_ms = sample.first_ms / sample.successes as u64;
        }
        s.fail = (s.fail + sample.failures.min(3)).min(30);
        s.last = now_secs();
    }
    save_stats(&table);
}

pub fn count(size: u64, legacy: bool) -> u64 {
    const M: u64 = 1024 * 1024;
    let old = if size >= 16 * M {
        8
    } else if size >= 6 * M {
        6
    } else {
        4
    };
    if legacy {
        return old;
    }
    let block = if size <= 128 * M {
        2 * M
    } else if size <= 1024 * M {
        4 * M
    } else {
        8 * M
    };
    old.max(size.div_ceil(block)).min(65536)
}
struct Chunk {
    id: u64,
    start: u64,
    end: u64,
    have: u64,
    failures: usize,
    moves: u8,
}
enum Problem {
    Network,
    Unsupported,
    Local(String),
    Yield,
    Cancel,
}
struct Transfer<'a> {
    url: &'a str,
    dir: &'a Path,
    target: &'a str,
    size: u64,
    received: AtomicU64,
    cancel: &'a AtomicBool,
    fastest: AtomicU64,
    best: AtomicUsize,
    samples: Mutex<HashMap<String, Sample>>,
}
impl Transfer<'_> {
    fn fetch(
        &self,
        c: &mut Chunk,
        agent: &ureq::Agent,
        prefix: &str,
        lane: usize,
    ) -> Result<(), Problem> {
        let from = c.start + c.have;
        let start = Instant::now();
        let response = agent
            .get(&format!("{prefix}{}", self.url))
            .set("Range", &format!("bytes={from}-{}", c.end))
            .set("Accept-Encoding", "identity")
            .call()
            .map_err(|_| Problem::Network)?;
        if response.status() == 200 {
            return Err(Problem::Unsupported);
        }
        if response.status() != 206
            || !integrity::range_ok(response.header("Content-Range"), from, c.end, self.size)
            || response
                .header("Content-Length")
                .is_some_and(|s| s.parse().ok() != Some(c.end - from + 1))
            || response
                .header("Content-Encoding")
                .is_some_and(|s| !s.eq_ignore_ascii_case("identity"))
            || response.header("Content-Type").is_some_and(|s| {
                s.starts_with("text/html") && !self.target.to_lowercase().ends_with(".html")
            })
        {
            return Err(Problem::Network);
        }
        let path = self.dir.join(format!("{}.part{}", self.target, c.id));
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| Problem::Local(e.to_string()))?;
        let mut reader = response.into_reader();
        let mut buf = vec![0u8; 128 * 1024];
        let mut bytes = 0;
        let mut first_ms = 0;
        while c.start + c.have <= c.end {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(Problem::Cancel);
            }
            let n = reader.read(&mut buf).map_err(|_| Problem::Network)?;
            if n == 0 || n as u64 > c.end + 1 - c.start - c.have {
                return Err(Problem::Network);
            }
            if bytes == 0 {
                first_ms = start.elapsed().as_millis() as u64;
            }
            file.write_all(&buf[..n])
                .map_err(|e| Problem::Local(e.to_string()))?;
            c.have += n as u64;
            bytes += n as u64;
            self.received.fetch_add(n as u64, Ordering::Relaxed);
            // 已验证更快的线路可以接手慢片的剩余区间。单片最多迁移两次。
            if c.moves < 2
                && c.end + 1 - c.start - c.have > 256 * 1024
                && start.elapsed().as_secs() >= 5
                && self.best.load(Ordering::Relaxed) != lane
                && (bytes as f64 / start.elapsed().as_secs_f64()) * 3.0
                    < self.fastest.load(Ordering::Relaxed) as f64
            {
                return Err(Problem::Yield);
            }
        }
        let seconds = start.elapsed().as_secs_f64().max(0.05);
        let speed = (bytes as f64 / seconds) as u64;
        if speed > self.fastest.fetch_max(speed, Ordering::Relaxed) {
            self.best.store(lane, Ordering::Relaxed);
        }
        let mut stats = self.samples.lock().unwrap();
        let sample = stats.entry(prefix.to_string()).or_default();
        sample.bytes += bytes;
        sample.seconds += seconds;
        sample.first_ms += first_ms;
        sample.successes += 1;
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub fn fetch_blocks(
    url: &str,
    routes: &[(String, String)],
    offset: usize,
    dir: &Path,
    target: &str,
    size: u64,
    prog: &Arc<Mutex<Vec<FileProg>>>,
    idx: usize,
    cancel: &AtomicBool,
    dead: &Mutex<Vec<String>>,
) -> Result<u64, String> {
    if routes.is_empty() || size < 2 * 1024 * 1024 {
        return Err("RANGE_SKIP".into());
    }
    let segs = read_meta(&meta_path(&dir.to_path_buf(), target))
        .map(|m| m.blocks)
        .filter(|&n| n == count(size, true) || n == count(size, false))
        .ok_or("断点清单无效")?;
    let per = size / segs;
    let mut queue = VecDeque::new();
    let mut before = 0;
    for id in 0..segs {
        let start = id * per;
        let end = if id + 1 == segs {
            size - 1
        } else {
            start + per - 1
        };
        let have = fs::metadata(dir.join(format!("{target}.part{id}")))
            .map(|m| m.len())
            .unwrap_or(0);
        if have > end - start + 1 {
            return Err("分片长度异常，请清理该文件的断点".into());
        }
        before += have;
        if have <= end - start {
            queue.push_back(Chunk {
                id,
                start,
                end,
                have,
                failures: 0,
                moves: 0,
            });
        }
    }
    let night = peak();
    let work = Mutex::new(queue);
    let transfer = Transfer {
        url,
        dir,
        target,
        size,
        received: AtomicU64::new(before),
        cancel,
        fastest: AtomicU64::new(0),
        best: AtomicUsize::new(0),
        samples: Mutex::new(HashMap::new()),
    };
    let error = Mutex::new(None);
    let unavailable = Mutex::new(vec![false; routes.len()]);
    let unsupported = AtomicBool::new(false);
    let switched = AtomicBool::new(false);
    let lanes = routes.len().min(if night { 5 } else { 3 });
    let workers = (segs as usize)
        .min(if night {
            6
        } else if routes.len() > lanes {
            7
        } else {
            8
        })
        .min((lanes * if night { 2 } else { 3 }).max(4));
    let active = Mutex::new(vec![0usize; routes.len()]);
    let spare = AtomicBool::new(false);
    let begin = Instant::now();
    std::thread::scope(|scope| {
        let worker = |id: usize| {
            let agent = dl_agent();
            let mut route = (offset + id % lanes) % routes.len();
            if id == workers {
                route = (offset + lanes) % routes.len();
            }
            loop {
                if cancel.load(Ordering::Relaxed) || error.lock().unwrap().is_some() {
                    break;
                }
                let mut chunk = match work.lock().unwrap().pop_front() {
                    Some(c) => c,
                    None => break,
                };
                loop {
                    if cancel.load(Ordering::Relaxed) || error.lock().unwrap().is_some() {
                        return;
                    }
                    let next = {
                        let bad = unavailable.lock().unwrap();
                        let mut active = active.lock().unwrap();
                        let limit = if lanes == 1 {
                            workers
                        } else if night {
                            2
                        } else {
                            3
                        };
                        let usable = |i: usize| !bad[i] && active[i] < limit;
                        let n = (0..routes.len())
                            .map(|x| (route + x) % routes.len())
                            .find(|&i| usable(i));
                        if let Some(i) = n {
                            active[i] += 1;
                        }
                        n
                    };
                    let Some(i) = next else {
                        if unavailable.lock().unwrap().iter().all(|bad| *bad) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(80));
                        continue;
                    };
                    route = i;
                    let (name, prefix) = &routes[i];
                    let result = transfer.fetch(&mut chunk, &agent, prefix, i);
                    active.lock().unwrap()[i] -= 1;
                    match result {
                        Ok(()) => break,
                        Err(Problem::Cancel) => return,
                        Err(Problem::Local(e)) => {
                            *error.lock().unwrap() = Some(format!("写入分片失败：{e}"));
                            return;
                        }
                        Err(Problem::Yield) => {
                            chunk.moves += 1;
                            route = transfer.best.load(Ordering::Relaxed);
                        }
                        Err(problem) => {
                            if matches!(problem, Problem::Unsupported) {
                                unsupported.store(true, Ordering::Relaxed);
                            } else {
                                transfer
                                    .samples
                                    .lock()
                                    .unwrap()
                                    .entry(prefix.clone())
                                    .or_default()
                                    .failures += 1;
                                let mut d = dead.lock().unwrap();
                                if !d.contains(name) {
                                    d.push(name.clone());
                                }
                            }
                            unavailable.lock().unwrap()[i] = true;
                            chunk.failures += 1;
                            if chunk.failures >= routes.len().min(5) {
                                return;
                            }
                            route = (route + 1) % routes.len();
                        }
                    }
                    switched.store(true, Ordering::Relaxed);
                }
            }
        };
        let mut handles: Vec<_> = (0..workers)
            .map(|i| scope.spawn(move || worker(i)))
            .collect();
        let mut last = (Instant::now(), before);
        while handles.iter().any(|h| !h.is_finished()) {
            std::thread::sleep(Duration::from_millis(120));
            let got = transfer.received.load(Ordering::Relaxed);
            let in_use = active.lock().unwrap().iter().filter(|&&x| x > 0).count();
            set_prog(prog, idx, |p| {
                p.received = got;
                p.total = size;
                p.note = if switched.swap(false, Ordering::Relaxed) {
                    NOTE_SWITCH.into()
                } else {
                    format!(
                        "{} · {} 条线路 · {} 个分片",
                        if night {
                            "晚高峰模式"
                        } else {
                            "智能调度"
                        },
                        in_use,
                        segs
                    )
                };
            });
            if last.0.elapsed().as_secs() >= 6 {
                // 后备线路直接试取一个未领取的块，既测实速也不浪费流量。
                if workers < 8
                    && routes.len() > lanes
                    && !work.lock().unwrap().is_empty()
                    && !spare.load(Ordering::Relaxed)
                    && got - last.1 < 1200 * 1024
                    && begin.elapsed().as_secs() >= 6
                {
                    spare.store(true, Ordering::Relaxed);
                    handles.push(scope.spawn(move || worker(workers)));
                }
                last = (Instant::now(), got);
            }
        }
    });
    if cancel.load(Ordering::Relaxed) {
        return Err("CANCELLED".into());
    }
    if let Some(msg) = error.into_inner().unwrap() {
        return Err(msg);
    }
    if url.starts_with("https://github.com/") {
        learn(transfer.samples.into_inner().unwrap(), night);
    }
    if transfer.received.load(Ordering::Relaxed) != size {
        return Err(if unsupported.load(Ordering::Relaxed) {
            "RANGE_UNSUPPORTED"
        } else {
            "ROUTES_DEAD"
        }
        .into());
    }
    Ok(segs)
}
