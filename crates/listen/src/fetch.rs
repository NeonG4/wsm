//! Downloading model files once, surviving dropped connections.

use std::io::{Read, Write};
use std::path::Path;

use anyhow::{Context, bail};

/// `url` saved as `path`, unless it's there already. Big files report progress as
/// "Downloading <what> (once)… 40% of 1.5 GB".
pub fn file(url: &str, path: &Path, what: &str, progress: &dyn Fn(String)) -> anyhow::Result<()> {
    if path.exists() {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(None)
        .connect_timeout(std::time::Duration::from_secs(20))
        .user_agent("wsm-listen")
        .build()?;
    let part = path.with_extension(format!("{}.part", path.extension().and_then(|e| e.to_str()).unwrap_or("")));
    // Connections get dropped now and then: pick up where it left off.
    let mut tries = 0;
    loop {
        match fetch(&client, url, &part, what, progress) {
            Ok(()) => break,
            Err(e) if tries < 12 => {
                tries += 1;
                eprintln!("download of {url} interrupted ({e:#}); trying again");
                std::thread::sleep(std::time::Duration::from_secs(2 * tries));
            }
            Err(e) => return Err(e),
        }
    }
    std::fs::rename(&part, path)?;
    Ok(())
}

/// Download `url` into `part`, continuing what's already there.
fn fetch(client: &reqwest::blocking::Client, url: &str, part: &Path, what: &str, progress: &dyn Fn(String)) -> anyhow::Result<()> {
    let have = std::fs::metadata(part).map_or(0, |m| m.len());
    let mut req = client.get(url);
    if have > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={have}-"));
    }
    let mut res = req.send().and_then(|r| r.error_for_status()).with_context(|| format!("downloading {url}"))?;
    // 206: the rest of it; 200: the server starts over.
    let resumed = res.status() == reqwest::StatusCode::PARTIAL_CONTENT;
    let mut done = if resumed { have } else { 0 };
    let total = res.content_length().map(|len| len + done);
    let mut file = std::fs::OpenOptions::new().create(true).write(true).append(resumed).truncate(!resumed).open(part)?;
    let mut shown = u64::MAX;
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = res.read(&mut buf).with_context(|| format!("downloading {url}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        done += n as u64;
        if let Some(total) = total.filter(|&t| t > 10_000_000) {
            let pct = done * 100 / total;
            if pct != shown {
                shown = pct;
                let size = if total >= 1_000_000_000 { format!("{:.1} GB", total as f64 / 1e9) } else { format!("{} MB", total / 1_000_000) };
                progress(format!("Downloading {what} (once)… {pct}% of {size}"));
            }
        }
    }
    file.flush()?;
    if total.is_some_and(|t| t != done) {
        bail!("cut short at {done} bytes");
    }
    Ok(())
}
