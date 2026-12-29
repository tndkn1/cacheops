//! Docker のビルドキャッシュと、使われていないイメージ。読むのも消すのも docker コマンドで行う。
//! ボリュームは中身がデータなので提案しない。

use crate::scan::{Action, Found, Item, Risk};
use crate::util::{argv, fmt_size, run_cmd};
use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use std::collections::HashMap;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Df {
    #[serde(default)]
    images: Option<Vec<Image>>,
    #[serde(default)]
    build_cache: Option<Vec<Cache>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Image {
    #[serde(rename = "ID")]
    id: String,
    repository: String,
    tag: String,
    containers: String,
    unique_size: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Cache {
    in_use: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    last_used_at: String,
    size: String,
}

/// docker の表示 ("7.186GB"、"12.9kB")。1000 が単位
pub fn parse_docker_size(s: &str) -> Option<u64> {
    let i = s.find(|c: char| c.is_ascii_alphabetic())?;
    let n: f64 = s[..i].trim().parse().ok()?;
    let m = match &s[i..] {
        "B" => 1.0,
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        _ => return None,
    };
    Some((n * m) as u64)
}

/// "2026-11-23 13:02:44.046730409 +0000 UTC" か RFC 3339
pub fn parse_docker_time(s: &str) -> Option<i64> {
    if let Ok(t) = s.parse::<jiff::Timestamp>() {
        return Some(t.as_second());
    }
    let mut p = s.split_whitespace();
    let t = format!("{} {} {}", p.next()?, p.next()?, p.next()?);
    jiff::Timestamp::strptime("%Y-%m-%d %H:%M:%S%.f %z", &t).ok().map(|t| t.as_second())
}

fn valid_id(s: &str) -> bool {
    s.strip_prefix("sha256:").is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// docker の引数に渡してよい名前 (先頭が - のものなどを外す)
fn valid_ref(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.len() < 512
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-/:".contains(c))
}

pub fn scan(now: i64, idle: i64, min: u64) -> Result<Vec<Found>> {
    let df = run_cmd(&argv(&["docker", "system", "df", "-v", "--format", "json"]), TIMEOUT)?;
    let parsed: Df = serde_json::from_str(&df).context("docker system df の出力を読めない")?;
    let ids: Vec<String> = parsed.images.iter().flatten().map(|i| i.id.clone()).filter(|i| valid_id(i)).collect();
    let mut tagged = String::new();
    if !ids.is_empty() {
        // 手元に置いた (pull・build・tag した) 時刻。一覧の CreatedAt は作った人のビルドの日付なので使わない
        let mut a = argv(&["docker", "image", "inspect", "--format", "{{.Id}} {{json .Metadata.LastTagTime}}", "--"]);
        a.extend(ids);
        tagged = run_cmd(&a, TIMEOUT)?;
    }
    evaluate(parsed, &tagged, now, idle, min)
}

fn evaluate(df: Df, tagged: &str, now: i64, idle: i64, min: u64) -> Result<Vec<Found>> {
    let bad = |s: &str| anyhow!("docker のサイズの書式を読めない: {s:?}");
    let mut out = vec![];

    let (mut bytes, mut n, mut newest) = (0, 0, 0);
    for c in df.build_cache.iter().flatten().filter(|c| c.in_use == "false") {
        // 使った時刻がなければ作った時刻。どちらも読めなければ数えない
        let Some(t) = parse_docker_time(&c.last_used_at).or_else(|| parse_docker_time(&c.created_at)) else { continue };
        if now - t >= idle {
            bytes += parse_docker_size(&c.size).ok_or_else(|| bad(&c.size))?;
            n += 1;
            newest = newest.max(t);
        }
    }
    if bytes >= min {
        let until = format!("until={}h", (idle + 3599) / 3600);
        out.push(Found {
            item: Item {
                scope: "docker".into(),
                kind: "docker-build-cache".into(),
                target: "docker builder".into(),
                title: "Docker のビルドキャッシュ".into(),
                bytes,
                newest,
                risk: Risk::Safe,
                why: format!("{} 日以上使っていない {n} 件", idle / 86400),
                note: "次のビルドが遅くなる".into(),
            },
            action: Action::Run(argv(&["docker", "builder", "prune", "--force", "--filter", &until])),
            project: None,
        });
    }

    let times: HashMap<&str, i64> = tagged
        .lines()
        .filter_map(|l| {
            let (id, t) = l.split_once(' ')?;
            Some((id, parse_docker_time(t.trim_matches('"'))?))
        })
        .collect();
    for i in df.images.iter().flatten().filter(|i| i.containers == "0" && valid_id(&i.id)) {
        let Some(&t) = times.get(i.id.as_str()) else { continue };
        let bytes = parse_docker_size(&i.unique_size).ok_or_else(|| bad(&i.unique_size))?;
        if now - t < idle || bytes < min {
            continue;
        }
        let dangling = i.repository == "<none>" || i.tag == "<none>";
        let name = if dangling { i.id.clone() } else { format!("{}:{}", i.repository, i.tag) };
        if !valid_ref(&name) {
            continue;
        }
        out.push(Found {
            item: Item {
                scope: "docker".into(),
                kind: "docker-image".into(),
                target: format!("{name} ({})", &i.id[7..19]),
                title: if dangling {
                    "名前のない Docker イメージ"
                } else {
                    "使われていない Docker イメージ"
                }
                .into(),
                bytes,
                newest: t,
                risk: Risk::Caution,
                why: "使っているコンテナがない (止まっているものも含めて)".into(),
                note: "レジストリにないもの (手元でビルドしたものなど) は取り直せない".into(),
            },
            // --force を付けないので、消す時点で使われていれば docker が断る
            action: Action::Run(argv(&["docker", "image", "rm", "--", &name])),
            project: None,
        });
    }
    log::debug!("docker: 候補 {} 件 / ビルドキャッシュ {}", out.len(), fmt_size(bytes));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(parse_docker_size("7.186GB"), Some(7_186_000_000));
        assert_eq!(parse_docker_size("0B"), Some(0));
        assert_eq!(parse_docker_size("N/A"), None);
        assert_eq!(parse_docker_time("2026-11-23 13:02:44.046730409 +0000 UTC"), Some(1795438964));
        assert_eq!(parse_docker_time("2026-12-19 12:36:00 +0900 JST"), Some(1797651360));
        assert_eq!(parse_docker_time(""), None);
        assert!(!valid_ref("--all"));
        assert!(!valid_ref("a b"));
    }

    #[test]
    fn proposes_only_old_and_unused() {
        let id = |c: char| format!("sha256:{}", c.to_string().repeat(64));
        let img = |c, repo: &str, containers: &str| {
            serde_json::json!({"ID": id(c), "Repository": repo, "Tag": "1", "Containers": containers,
                "Size": "500MB", "UniqueSize": "400MB"})
        };
        let df = serde_json::json!({
            "Images": [img('a', "old", "0"), img('b', "running", "1"), img('c', "fresh", "0"), img('d', "--all", "0")],
            "Volumes": [{"Name": "data", "Links": "0", "Size": "9GB"}],
            "BuildCache": [
                {"InUse": "false", "CreatedAt": "2026-01-01 00:00:00 +0000 UTC", "LastUsedAt": "2026-01-02 00:00:00 +0000 UTC", "Size": "300MB"},
                {"InUse": "false", "CreatedAt": "2026-01-01 00:00:00 +0000 UTC", "LastUsedAt": "2026-12-25 00:00:00 +0000 UTC", "Size": "5GB"},
                {"InUse": "true", "CreatedAt": "2026-01-01 00:00:00 +0000 UTC", "LastUsedAt": "", "Size": "7GB"}
            ]
        });
        let tagged = format!(
            "{} \"2026-01-01T00:00:00Z\"\n{} \"2026-01-01T00:00:00Z\"\n{} \"2026-12-25T00:00:00Z\"\n{} \"2026-01-01T00:00:00Z\"\n",
            id('a'),
            id('b'),
            id('c'),
            id('d')
        );
        let now = parse_docker_time("2026-12-26T00:00:00Z").unwrap();
        let f = evaluate(serde_json::from_value(df).unwrap(), &tagged, now, 30 * 86400, 100 << 20).unwrap();
        let got: Vec<_> = f.iter().map(|f| (f.item.kind.as_str(), f.item.bytes)).collect();
        assert_eq!(got, [("docker-build-cache", 300_000_000), ("docker-image", 400_000_000)]);
        assert!(f[1].item.target.starts_with("old:1 "));
        let Action::Run(a) = &f[0].action else { panic!() };
        assert_eq!(a.last().unwrap(), "until=720h");
        assert!(!f.iter().any(|f| f.item.target.contains("data")), "ボリュームは提案しない");
    }
}
