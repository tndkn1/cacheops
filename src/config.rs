//! 設定 (/etc/cacheops/config.yaml)。未知のキーはエラーにする

use crate::util::{parse_duration, parse_size};
use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;

/// 検出の範囲。scan.disable で止められる
pub const SCOPES: [&str; 8] = ["packages", "user-cache", "dev", "docker", "journal", "logs", "tmp", "crash"];

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub host_label: String,
    pub data_dir: String,
    pub secrets_file: String,
    pub scan: Scan,
    pub notify: Notify,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Scan {
    pub disable: Vec<String>,
    pub exclude: Vec<String>,
    pub min_size: String,
    pub large: String,
    pub idle: String,
    pub homes: Vec<String>,
    pub dev_roots: Vec<String>,
    pub log_dir: String,
    pub logs_idle: String,
    pub journal_max: String,
    pub tmp_dirs: Vec<String>,
    pub tmp_idle: String,
    pub crash_dirs: Vec<String>,
    pub crash_idle: String,
    pub max_entries: u64,
    pub timeout: String,
    /// 試験用。ホストの systemd・cron の参照を見ない (設定ファイルからは変えられない)
    #[serde(skip)]
    pub skip_system_refs: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Notify {
    pub enabled: bool,
    pub webhook_env: String,
    pub remind_every: String,
    pub report_resolved: bool,
    pub quiet_when_empty: bool,
    pub max_items: usize,
    pub mention: String,
    pub mention_disk_percent: u64,
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

impl Default for Config {
    fn default() -> Self {
        Config {
            host_label: String::new(),
            data_dir: "/var/lib/cacheops".into(),
            secrets_file: "/etc/cacheops/secrets.env".into(),
            scan: Scan::default(),
            notify: Notify::default(),
        }
    }
}

impl Default for Scan {
    fn default() -> Self {
        Scan {
            disable: vec![],
            exclude: vec![],
            min_size: "100M".into(),
            large: "1G".into(),
            idle: "30d".into(),
            homes: vec![],
            dev_roots: vec![],
            log_dir: "/var/log".into(),
            logs_idle: "90d".into(),
            journal_max: "1G".into(),
            tmp_dirs: strs(&["/tmp", "/var/tmp"]),
            tmp_idle: "10d".into(),
            crash_dirs: strs(&["/var/crash", "/var/lib/systemd/coredump"]),
            crash_idle: "14d".into(),
            max_entries: 10_000_000,
            timeout: "20m".into(),
            skip_system_refs: false,
        }
    }
}

impl Default for Notify {
    fn default() -> Self {
        Notify {
            enabled: true,
            webhook_env: "SLACK_WEBHOOK_URL".into(),
            remind_every: "7d".into(),
            report_resolved: true,
            quiet_when_empty: true,
            max_items: 20,
            mention: "<!here>".into(),
            mention_disk_percent: 85,
        }
    }
}

/// 設定を読む。誤って書いた秘密がログに残らないよう、エラーには入力の値もキーも含めない (ADR 0009)。
/// ライブラリのエラーは原文や値を持つので、位置と種類だけを取り出し、原因としてもつながない
fn parse(text: &str) -> Result<Config> {
    use serde_saphyr::Error as E;
    let opt = serde_saphyr::options! { with_snippet: false };
    serde_saphyr::from_str_with_options(text, opt).map_err(|e| {
        let e = e.without_snippet();
        let what = match e {
            E::SerdeUnknownField { expected, .. } => format!("不明なキー (使えるもの: {})", expected.join(", ")),
            E::DuplicateMappingKey { .. } => "同じキーが 2 度ある".into(),
            _ => "YAML の構文か値の型の誤り".into(),
        };
        match e.location() {
            Some(l) => anyhow!("{} 行 {} 列: {what}", l.line(), l.column()),
            None => anyhow!("{what}"),
        }
    })
}

impl Config {
    pub fn load(path: &str) -> Result<Config> {
        let text = std::fs::read_to_string(path).with_context(|| format!("設定を読めない: {path}"))?;
        let c: Config = parse(&text).with_context(|| format!("設定の形式が不正: {path}"))?;
        c.validate()?;
        Ok(c)
    }

    pub fn validate(&self) -> Result<()> {
        let s = &self.scan;
        if s.disable.iter().any(|d| !SCOPES.contains(&d.as_str())) {
            bail!("scan.disable に不明なものがある (使えるもの: {})", SCOPES.join(", "));
        }
        for (k, v) in [("min_size", &s.min_size), ("large", &s.large), ("journal_max", &s.journal_max)] {
            if parse_size(v).with_context(|| format!("scan.{k}"))? == 0 {
                bail!("scan.{k} は 0 より大きくする");
            }
        }
        for (k, v) in [
            ("idle", &s.idle),
            ("logs_idle", &s.logs_idle),
            ("tmp_idle", &s.tmp_idle),
            ("crash_idle", &s.crash_idle),
            ("timeout", &s.timeout),
        ] {
            // 0 や負にすると、使っている最中のものまで候補になる
            if parse_duration(v).with_context(|| format!("scan.{k}"))? <= 0 {
                bail!("scan.{k} は 0 より大きくする");
            }
        }
        for (k, v) in [
            ("homes", s.homes.as_slice()),
            ("dev_roots", &s.dev_roots),
            ("log_dir", std::slice::from_ref(&s.log_dir)),
            ("tmp_dirs", &s.tmp_dirs),
            ("crash_dirs", &s.crash_dirs),
        ] {
            if v.iter()
                .any(|p| !p.starts_with('/') || p.trim_matches('/').is_empty() || p.split('/').any(|c| c == ".."))
            {
                bail!("scan.{k} のパスは / 以外の絶対パスで、.. を含めない");
            }
        }
        // 変数名の代わりに URL そのものを書く誤りを、ここで止める
        let env = &self.notify.webhook_env;
        if env.is_empty() || !env.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            bail!("notify.webhook_env は環境変数の名前 (英数字と _) にする。URL は secrets_file に書く");
        }
        if parse_duration(&self.notify.remind_every).context("notify.remind_every")? < 0 {
            bail!("notify.remind_every は 0 以上にする");
        }
        Ok(())
    }

    pub fn host(&self) -> String {
        if !self.host_label.is_empty() {
            return self.host_label.clone();
        }
        rustix::system::uname().nodename().to_string_lossy().into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_matches_defaults() {
        let c: Config = serde_saphyr::from_str(include_str!("../config/cacheops.example.yaml")).unwrap();
        c.validate().unwrap();
        assert_eq!(format!("{c:?}"), format!("{:?}", Config::default()), "例は既定値をそのまま書く");
    }

    #[test]
    fn rejects_dangerous_or_unknown() {
        for y in [
            "scna: {}",
            "scan: {disable: [dokcer]}",
            "scan: {idle: 0}",
            "scan: {tmp_idle: -1d}",
            "scan: {min_size: 0}",
            "scan: {homes: [/]}",
            "scan: {tmp_dirs: [/tmp/../etc]}",
            "scan: {log_dir: var/log}",
        ] {
            let bad = serde_saphyr::from_str::<Config>(y).map(|c| c.validate().is_err()).unwrap_or(true);
            assert!(bad, "{y}");
        }
    }

    /// YAML のライブラリを替えたり上げたりしたときに、読み方が黙って変わらないように
    #[test]
    fn yaml_reading_is_stable() {
        let ok = |y: &str| serde_saphyr::from_str::<Config>(y).unwrap_or_else(|e| panic!("{y:?}: {e}"));
        assert_eq!(format!("{:?}", ok("# 注記だけ\n")), format!("{:?}", Config::default()));
        assert_eq!(ok("host_label: 0123").host_label, "0123");
        assert_eq!(ok("scan: {idle: 30}").scan.idle, "30");
        assert_eq!(ok("notify: {remind_every: 0}").notify.remind_every, "0");
        assert!(!ok("notify: {enabled: false}").notify.enabled);
        for y in
            ["scan:", "host_label: null", "notify: {max_items: 1}\nnotify: {}", "scan: {max_entries: -1}", "{}\n--- {}"]
        {
            assert!(serde_saphyr::from_str::<Config>(y).is_err(), "{y:?}");
        }
    }
}
