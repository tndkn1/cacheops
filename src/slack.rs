//! Slack Incoming Webhook への通知 (Block Kit)

use crate::config::Notify;
use crate::scan::Risk;
use crate::store::Row;
use crate::util::{Mode, clean_text, fmt_size, trunc};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

const MAX_TEXT: usize = 2900; // section の text は 3000 文字まで
const MAX_BLOCKS: usize = 48; // 1 メッセージ 50 ブロックまで

#[derive(Debug, Clone)]
pub struct Disk {
    pub path: String,
    pub percent: u64,
    pub free: u64,
}

pub struct Report {
    /// 省略できない。題名に必ず出す
    pub mode: Mode,
    pub host: String,
    pub date: String,
    pub due: Vec<Row>,
    pub gone: Vec<Row>,
    /// 今回は載せないものも含めた、未対応の件数と合計
    pub open: (usize, u64),
    pub disks: Vec<Disk>,
    pub warnings: Vec<String>,
}

impl Report {
    pub fn is_empty(&self) -> bool {
        self.due.is_empty() && self.gone.is_empty() && self.warnings.is_empty()
    }
}

/// mrkdwn の特別な文字を無効にする。ファイル名に <!channel> などがあってもメンションにならない
pub fn esc(s: &str) -> String {
    clean_text(s).replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn code(s: &str) -> String {
    format!("`{}`", esc(&trunc(s, 200)).replace('`', "'"))
}

fn line(r: &Row) -> String {
    let i = &r.item;
    let tag = match &r.last_notified {
        Some(_) => format!("未対応 {}〜", r.first_seen.get(..10).unwrap_or("")),
        None => ":new:".into(),
    };
    format!(
        "*#{}*  *{}*  {}  {tag}\n      {}\n      {}。{}",
        r.id,
        fmt_size(i.bytes),
        esc(&i.title),
        code(&i.target),
        esc(&i.why),
        esc(&i.note)
    )
}

fn section(t: &str) -> Value {
    json!({"type": "section", "text": {"type": "mrkdwn", "text": t}})
}

fn group(blocks: &mut Vec<Value>, head: &str, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    blocks.push(json!({"type": "divider"}));
    let mut cur = head.to_string();
    for l in lines {
        let l = trunc(l, MAX_TEXT / 2);
        if cur.chars().count() + l.chars().count() + 1 > MAX_TEXT {
            blocks.push(section(&cur));
            cur = l;
        } else {
            cur = format!("{cur}\n{l}");
        }
    }
    blocks.push(section(&cur));
}

pub fn render(cfg: &Notify, rp: &Report) -> Value {
    let title = format!("[{}] 削除の提案 {} {}", rp.mode.label(), rp.host, rp.date);
    let sum = |v: &[Row]| fmt_size(v.iter().map(|r| r.item.bytes).sum());
    let mut parts = vec![];
    if !rp.due.is_empty() {
        parts.push(format!("提案 {} 件・計 {}", rp.due.len(), sum(&rp.due)));
    }
    if rp.open.0 > rp.due.len() {
        parts.push(format!("未対応の全体 {} 件・計 {}", rp.open.0, fmt_size(rp.open.1)));
    }
    if !rp.gone.is_empty() {
        parts.push(format!("片付いた {} 件", rp.gone.len()));
    }
    let summary = if parts.is_empty() { "提案なし".to_string() } else { parts.join(" / ") };
    let disks: Vec<String> =
        rp.disks.iter().map(|d| format!("{} 使用 {}% (空き {})", code(&d.path), d.percent, fmt_size(d.free))).collect();
    let full = rp.disks.iter().any(|d| d.percent >= cfg.mention_disk_percent);
    let mention = if full && rp.mode == Mode::Live && !cfg.mention.is_empty() {
        format!("{} ", cfg.mention)
    } else {
        String::new()
    };
    let mut blocks = vec![
        json!({"type": "header", "text": {"type": "plain_text", "text": trunc(&clean_text(&title), 150)}}),
        section(&format!("{mention}{summary}\n:floppy_disk: {}", disks.join(" / "))),
    ];

    let shown = &rp.due[..rp.due.len().min(cfg.max_items.max(1))];
    let of = |risk: Risk| shown.iter().filter(|r| r.item.risk == risk).collect::<Vec<_>>();
    let ids = |v: &[&Row]| v.iter().map(|r| r.id.to_string()).collect::<Vec<_>>().join(" ");
    for (risk, head) in [
        (Risk::Safe, ":large_green_circle: *作り直せるもの*"),
        (Risk::Caution, ":large_yellow_circle: *中身を確かめてから消すもの*"),
    ] {
        let v = of(risk);
        let mut lines: Vec<String> = v.iter().map(|r| line(r)).collect();
        if !v.is_empty() {
            lines.push(format!("内容の確認: `sudo cacheops clean {}`", ids(&v)));
        }
        group(&mut blocks, head, &lines);
    }
    if rp.due.len() > shown.len() {
        blocks.push(section(&format!("…ほか {} 件 (`sudo cacheops list` で一覧)", rp.due.len() - shown.len())));
    }
    if !rp.due.is_empty() {
        let help = "`clean` は確認だけ。消すときは `--execute` を付ける。残すものは `sudo cacheops keep <番号>`";
        blocks.push(json!({"type": "context", "elements": [{"type": "mrkdwn", "text": help}]}));
    }
    let gone: Vec<String> = rp
        .gone
        .iter()
        .take(15)
        .map(|r| format!(":white_check_mark: #{} {} {}", r.id, fmt_size(r.item.bytes), code(&r.item.target)))
        .collect();
    group(&mut blocks, "*片付いたもの* (消した・使われ始めた・条件から外れた)", &gone);
    let mut warn: Vec<String> =
        rp.warnings.iter().take(10).map(|w| format!(":warning: {}", esc(&trunc(w, 300)))).collect();
    if rp.warnings.len() > warn.len() {
        warn.push(format!("…ほか {} 件 (`sudo cacheops check` で全部)", rp.warnings.len() - warn.len()));
    }
    group(&mut blocks, "*警告* (調べられなかった範囲がある)", &warn);
    if blocks.len() > MAX_BLOCKS {
        blocks.truncate(MAX_BLOCKS);
        blocks.push(section("(長すぎるため省略。`sudo cacheops list` で一覧)"));
    }
    json!({"text": format!("{title}: {summary}"), "blocks": blocks})
}

/// 秘密 (Webhook の URL) を含みうるので、エラーは種類だけにする
fn describe(e: &ureq::Error) -> String {
    match e {
        ureq::Error::Timeout(_) => "時間切れ".into(),
        ureq::Error::HostNotFound => "名前を解決できない".into(),
        ureq::Error::ConnectionFailed => "接続できない".into(),
        ureq::Error::Io(e) => format!("通信エラー ({})", e.kind()),
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) => "TLS のエラー (証明書か時計を確かめる)".into(),
        _ => "通信エラー (Webhook の URL の書き方も確かめる)".into(),
    }
}

pub fn send(cfg: &Notify, payload: &Value) -> Result<()> {
    // 変数名の代わりに秘密を書く誤りがありうるので、エラーには変数名も出さず、項目の名前だけにする (ADR 0009)
    let url = std::env::var(&cfg.webhook_env).unwrap_or_default();
    if url.is_empty() {
        bail!("Slack の Webhook URL がない (notify.webhook_env に書いた名前の環境変数が空か未定義)");
    }
    if !url.starts_with("https://") && !url.starts_with("http://127.0.0.1:") {
        bail!("Slack の Webhook URL は https にする (notify.webhook_env に書いた名前の環境変数)");
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(20)))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .into();
    let mut resp = agent
        .post(&url)
        .header("Content-Type", "application/json")
        .send(payload.to_string().as_bytes())
        .map_err(|e| anyhow!("Slack に送れない: {}", describe(&e)))?;
    let status = resp.status().as_u16();
    let body = resp.body_mut().with_config().limit(4096).read_to_string().unwrap_or_default();
    if status != 200 {
        bail!("Slack が受け付けない: {status} {}", trunc(&clean_text(&body.replace(&url, "(URL)")), 200));
    }
    Ok(())
}
