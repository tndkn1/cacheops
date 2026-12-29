//! 小さな共通関数 (期間・サイズの解析、時刻、ログ、外部コマンド)

use anyhow::{Context, Result, anyhow, bail};
use jiff::{Timestamp, tz::TimeZone};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

/// '90m' '6h' '1d' '2w' や数値 (秒) を秒数にする。空 / "0" / "off" は 0。
pub fn parse_duration(v: &str) -> Result<i64> {
    let s = v.trim();
    if s.is_empty() || s == "0" || s == "off" || s == "false" {
        return Ok(0);
    }
    let (num, unit) = match s.char_indices().find(|(_, c)| c.is_ascii_alphabetic()) {
        Some((i, _)) => (&s[..i], s[i..].trim()),
        None => (s, ""),
    };
    let mul = match unit {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        "w" => 7 * 86400,
        _ => bail!("期間の書式が不正 (例: 30m, 6h, 1d, 2w)"),
    };
    let n: f64 = num.trim().parse().map_err(|_| anyhow!("期間の書式が不正 (例: 30m, 6h, 1d, 2w)"))?;
    Ok((n * mul as f64) as i64)
}

/// '4G' '512M' '1MiB' や数値 (バイト) をバイト数にする。空 / "0" は 0 (無制限)。
pub fn parse_size(v: &str) -> Result<u64> {
    let s = v.trim();
    if s.is_empty() || s == "0" || s == "off" {
        return Ok(0);
    }
    let up = s.to_ascii_uppercase();
    let up = up.trim_end_matches('B').trim_end_matches('I');
    let (num, mul) = match up.chars().last() {
        Some('K') => (&up[..up.len() - 1], 1u64 << 10),
        Some('M') => (&up[..up.len() - 1], 1 << 20),
        Some('G') => (&up[..up.len() - 1], 1 << 30),
        Some('T') => (&up[..up.len() - 1], 1 << 40),
        _ => (up, 1),
    };
    let n: f64 = num.trim().parse().map_err(|_| anyhow!("サイズの書式が不正 (例: 512K, 1M)"))?;
    Ok((n * mul as f64) as u64)
}

pub fn now_ts() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// UTC の ISO 8601 (秒まで)。状態 DB に書く形
pub fn iso(ts: i64) -> String {
    Timestamp::from_second(ts).map(|t| t.strftime("%Y-%m-%dT%H:%M:%S+00:00").to_string()).unwrap_or_default()
}

pub fn parse_iso(s: &str) -> Option<i64> {
    s.trim().parse::<Timestamp>().ok().map(|t| t.as_second())
}

pub fn local_date(ts: i64) -> String {
    local(ts, "%Y-%m-%d")
}

pub fn local(ts: i64, fmt: &str) -> String {
    Timestamp::from_second(ts)
        .map(|t| t.to_zoned_datetime(TimeZone::system()).strftime(fmt).to_string())
        .unwrap_or_default()
}

/// Python の fnmatch.fnmatch と同じく `*` が `/` にも一致する glob
pub fn fnmatch(name: &str, pat: &str) -> bool {
    fn m(n: &[char], p: &[char]) -> bool {
        match p.first() {
            None => n.is_empty(),
            Some('*') => (0..=n.len()).any(|i| m(&n[i..], &p[1..])),
            Some('?') => !n.is_empty() && m(&n[1..], &p[1..]),
            Some('[') => {
                let Some(end) = p.iter().skip(1).position(|&c| c == ']').map(|i| i + 1) else {
                    return n.first() == Some(&'[') && m(&n[1..], &p[1..]);
                };
                let Some(&c) = n.first() else { return false };
                let set = &p[1..end];
                let (neg, set) = if set.first() == Some(&'!') { (true, &set[1..]) } else { (false, set) };
                let mut hit = false;
                let mut i = 0;
                while i < set.len() {
                    if i + 2 < set.len() && set[i + 1] == '-' {
                        hit |= set[i] <= c && c <= set[i + 2];
                        i += 3;
                    } else {
                        hit |= set[i] == c;
                        i += 1;
                    }
                }
                hit != neg && m(&n[1..], &p[end + 1..])
            }
            Some(&c) => n.first() == Some(&c) && m(&n[1..], &p[1..]),
        }
    }
    let n: Vec<char> = name.chars().collect();
    let p: Vec<char> = pat.chars().collect();
    m(&n, &p)
}

/// 秘密のファイルを持ち主以外も読み書きできるなら、その権限 (下 9 ビット)。ないファイルや 0600 などは None
pub fn loose_secret_mode(path: &str) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    let m = std::fs::metadata(path).ok()?.permissions().mode() & 0o777;
    (m & 0o077 != 0).then_some(m)
}

/// KEY=VALUE 形式のファイルを読み、未設定の環境変数だけを埋める (systemd の EnvironmentFile 互換)
pub fn load_env_file(path: &str) {
    let Ok(text) = std::fs::read_to_string(path) else { return };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let k = k.trim().trim_start_matches("export ").trim();
        let mut v = v.trim();
        if v.len() >= 2 && (v.starts_with('"') && v.ends_with('"') || v.starts_with('\'') && v.ends_with('\'')) {
            v = &v[1..v.len() - 1];
        }
        if std::env::var_os(k).is_none() {
            // SAFETY: 起動直後、スレッドを作る前に呼ぶ
            unsafe { std::env::set_var(k, v) };
        }
    }
}

/// バイト数を人が読む形にする (1024 が単位)
pub fn fmt_size(b: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i + 1 < units.len() {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{b}B") } else { format!("{v:.1}{}", units[i]) }
}

pub fn trunc(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n - 1).collect::<String>() + "…" }
}

/// 端末やログに出す前に制御文字を落とす (ファイル名は誰でも付けられる)
pub fn clean_text(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { '?' } else { c }).collect()
}

// ------------------------------------------------------------------ 本番と試験の区別
/// 通知・ログ・記録の 1 件ずつに付ける印
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    Live = 0,
    DryRun = 1,
    Test = 2,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Live => "本番",
            Mode::DryRun => "dry-run",
            Mode::Test => "テスト",
        }
    }
}

static MODE: AtomicU8 = AtomicU8::new(Mode::DryRun as u8);

/// 以後のログの印を決める。決めるまでは dry-run
pub fn set_mode(m: Mode) {
    MODE.store(m as u8, Ordering::Relaxed);
}

fn mode_label() -> &'static str {
    match MODE.load(Ordering::Relaxed) {
        0 => Mode::Live.label(),
        2 => Mode::Test.label(),
        _ => Mode::DryRun.label(),
    }
}

// ------------------------------------------------------------------ ログ (標準エラー。systemd では journal に入る)
struct Logger;

impl log::Log for Logger {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        if r.target().starts_with("cacheops") {
            let line = format!("[{}] {} {}\n", mode_label(), r.level(), clean_text(&r.args().to_string()));
            let _ = std::io::stderr().write_all(line.as_bytes());
        }
    }
    fn flush(&self) {}
}

pub fn setup_logging(verbose: bool) {
    let _ = log::set_logger(&Logger);
    log::set_max_level(if verbose { log::LevelFilter::Debug } else { log::LevelFilter::Info });
}

// ------------------------------------------------------------------ 外部コマンド
const MAX_OUTPUT: u64 = 64 << 20;

/// 外部コマンドを、引数の配列・決まった PATH・最小の環境変数・時間の上限で実行し、標準出力を返す
pub fn run_cmd(argv: &[String], timeout: Duration) -> Result<String> {
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .env_clear()
        .env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("{} を実行できない", argv[0]))?;
    let reader = |r: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut b = vec![];
            let mut r = r.take(MAX_OUTPUT);
            let _ = r.read_to_end(&mut b);
            // 上限を超えた分は捨てる (パイプが詰まって止まらないように)
            let _ = std::io::copy(&mut r.into_inner(), &mut std::io::sink());
            b
        })
    };
    let out = reader(Box::new(child.stdout.take().unwrap()));
    let err = reader(Box::new(child.stderr.take().unwrap()));
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{} が {} 秒で終わらないので止めた", argv[0], timeout.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let out = String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned();
    if !status.success() {
        let err = String::from_utf8_lossy(&err.join().unwrap_or_default()).into_owned();
        bail!("{} が失敗した ({status}): {}", argv[0], trunc(&clean_text(err.trim()), 300));
    }
    Ok(out)
}

/// 決まった PATH にコマンドがあるか
pub fn has_cmd(name: &str) -> bool {
    ["/usr/local/sbin", "/usr/local/bin", "/usr/sbin", "/usr/bin", "/sbin", "/bin"]
        .iter()
        .any(|d| Path::new(d).join(name).is_file())
}

pub fn argv(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_sizes() {
        assert_eq!(parse_duration("30d").unwrap(), 30 * 86400);
        assert!(parse_duration("1y").is_err());
        assert_eq!(parse_size("100M").unwrap(), 100 << 20);
        assert_eq!(fmt_size(1536 << 20), "1.5GB");
        assert_eq!(fmt_size(10), "10B");
    }

    #[test]
    fn timestamps() {
        assert_eq!(iso(1797651360), "2026-12-19T03:36:00+00:00");
        // 状態 DB に書いた形をそのまま読める
        assert_eq!(parse_iso("2026-12-19T03:36:00+00:00"), Some(1797651360));
        assert_eq!(parse_iso("2026-12-19T12:36:00.5+09:00"), Some(1797651360));
        assert_eq!(parse_iso("2026-12-19"), None);
        assert_eq!(iso(i64::MAX), "");
        // 期限の比較は YYYY-MM-DD の文字列で行う
        assert_eq!(local_date(1797651360).len(), 10);
    }

    #[test]
    fn globbing() {
        assert!(fnmatch("/home/a/work/x/target", "/home/*/target"));
        assert!(!fnmatch("ab", "a[0-9]"));
    }

    #[test]
    fn secret_file_mode() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("secrets.env");
        std::fs::write(&p, "X=1\n").unwrap();
        for (mode, want) in [(0o600, None), (0o640, Some(0o640)), (0o604, Some(0o604))] {
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(loose_secret_mode(p.to_str().unwrap()), want);
        }
    }

    #[test]
    fn commands_time_out_and_report_failure() {
        let t = Instant::now();
        assert!(run_cmd(&argv(&["sleep", "30"]), Duration::from_millis(200)).is_err());
        assert!(t.elapsed() < Duration::from_secs(5));
        assert!(run_cmd(&argv(&["false"]), Duration::from_secs(5)).is_err());
        assert_eq!(run_cmd(&argv(&["echo", "$HOME;id"]), Duration::from_secs(5)).unwrap(), "$HOME;id\n");
    }
}
