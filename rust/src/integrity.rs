use super::*;
use ring::digest::{Context, SHA256};
use std::fs;

pub(super) fn digest(s: &str) -> String {
    let s = s.strip_prefix("sha256:").unwrap_or(s);
    if s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        s.to_ascii_lowercase()
    } else {
        String::new()
    }
}

pub(super) fn range_ok(header: Option<&str>, start: u64, end: u64, size: u64) -> bool {
    header.is_some_and(|v| {
        v.trim()
            .eq_ignore_ascii_case(&format!("bytes {start}-{end}/{size}"))
    })
}

// 以即将改名的文件为准，包括上次关机前下载的部分。
fn verify_part(
    row: &Row,
    part: &PathBuf,
    cancel: &AtomicBool,
) -> Result<(u64, &'static str), String> {
    let mut file = fs::File::open(part).map_err(|e| e.to_string())?;
    let size = file.metadata().map_err(|e| e.to_string())?.len();
    if row.size > 0 && size != row.size {
        return Err(format!("文件长度不符：{size}/{}", row.size));
    }
    if !row.verify {
        return Ok((size, "已关闭哈希校验"));
    }
    if row.digest.is_empty() {
        return Ok((size, "无 SHA-256 摘要"));
    }
    let mut ctx = Context::new(&SHA256);
    let mut buf = vec![0; 1024 * 1024];
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("已取消".into());
        }
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    let hash: String = ctx
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if hash != row.digest {
        drop(file);
        fs::remove_file(part).map_err(|e| format!("SHA-256 不匹配，清理损坏断点失败：{e}"))?;
        return Err("SHA-256 不匹配，已丢弃损坏的临时文件，请换线重下".into());
    }
    Ok((size, "SHA-256 通过"))
}

pub(super) fn finish(
    row: &Row,
    dir: &PathBuf,
    prog: &Arc<Mutex<Vec<FileProg>>>,
    idx: usize,
    cancel: &AtomicBool,
) {
    set_prog(prog, idx, |p| p.status = "校验中".into());
    let part = dir.join(format!("{}.part", row.target));
    let result = verify_part(row, &part, cancel).and_then(|(size, check)| {
        if cancel.load(Ordering::SeqCst) {
            return Err("已取消".into());
        }
        fs::rename(&part, dir.join(&row.target)).map_err(|e| format!("保存失败：{e}"))?;
        let _ = fs::remove_file(meta_path(dir, &row.target));
        let note = if write_info(row, dir).is_err() {
            "已完成，附档写入失败".into()
        } else {
            format!("完成 · {check}")
        };
        Ok((size, note))
    });
    set_prog(prog, idx, |p| {
        p.speed = 0.0;
        match result {
            Ok((n, note)) => {
                p.received = n;
                p.total = n;
                p.status = "完成".into();
                p.note = note;
                p.error.clear();
            }
            Err(e) => {
                p.status = if e == "已取消" {
                    "已取消"
                } else {
                    "失败"
                }
                .into();
                p.error = e;
            }
        }
    });
}

fn write_info(row: &Row, dir: &std::path::Path) -> std::io::Result<()> {
    let repo = &row.repo;
    if repo.split('/').count() != 2
        || !repo.split('/').all(|v| {
            !matches!(v, "" | "." | "..")
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
    {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    // 所有平台共享项目目录。并发任务分别用 create_new 领取缺少的文件，
    // 不截断已有说明，不因其他任务仍在写入而报错。
    let project = dir.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    let stem = repo.replace('/', "-");
    let url = format!("https://github.com/{repo}");
    let save = |suffix: &str, data: String| -> std::io::Result<()> {
        let path = project.join(format!("{stem}-{suffix}"));
        match fs::OpenOptions::new().create_new(true).write(true).open(&path) {
            Ok(mut file) => {
                if let Err(e) = file.write_all(data.as_bytes()) {
                    drop(file);
                    let _ = fs::remove_file(path);
                    return Err(e);
                }
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && path.is_file() => Ok(()),
            Err(e) => Err(e),
        }
    };
    let intro = if row.intro.trim().is_empty() {
        "请打开仓库查看 README。"
    } else {
        row.intro.trim()
    };
    save("仓库.html", format!(
        r#"<!doctype html><meta charset="utf-8"><meta name="referrer" content="no-referrer"><meta http-equiv="refresh" content="0;url={url}"><title>{repo}</title><a href="{url}">打开 {repo}</a>"#
    ))?;
    save("项目说明.txt", format!(
        "\u{feff}{repo}\r\n{intro}\r\n\r\n仓库：{url}\r\n发布页：{url}/releases\r\n"
    ))
}
