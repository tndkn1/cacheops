//! cacheops コマンド

use anyhow::{Result, bail};
use cacheops::config::Config;
use cacheops::pipeline::{self, RunOpts, exit};
use cacheops::scan::{self, Item, Risk};
use cacheops::slack;
use cacheops::util::{self, Mode, clean_text, fmt_size, local_date, now_ts};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "cacheops", version, about = "不要なキャッシュ・生成物・古いログを見つけて Slack に削除を提案する")]
struct Cli {
    /// 設定ファイル (既定: /etc/cacheops/config.yaml。なければ既定値)
    #[arg(short, long, global = true)]
    config: Option<String>,
    /// 詳細ログ
    #[arg(short, long, global = true)]
    verbose: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 調べて表示する (状態 DB も Slack も使わない)
    Check {
        #[arg(long)]
        json: bool,
    },
    /// 調べて状態 DB を更新し、Slack に提案する (毎日の実行)
    Run {
        /// 送らずに内容 (Slack の JSON) を表示する。通知済みにもしない
        #[arg(long)]
        dry_run: bool,
    },
    /// 提案の一覧
    List,
    /// 提案を番号で指定して消す。--execute を付けなければ、消すものを表示するだけ
    Clean {
        #[arg(required = true)]
        ids: Vec<i64>,
        /// 実際に消す
        #[arg(long)]
        execute: bool,
    },
    /// 提案を保留にする (知らせない・消せない)
    Keep {
        #[arg(required = true)]
        ids: Vec<i64>,
        /// 期限 (YYYY-MM-DD)。なければ無期限
        #[arg(long, value_parser = parse_date)]
        until: Option<jiff::civil::Date>,
        #[arg(long, default_value = "")]
        reason: String,
        /// 保留をやめる
        #[arg(long, conflicts_with_all = ["until", "reason"])]
        clear: bool,
    },
    /// 直近の実行と削除の記録
    History,
    /// Slack に届くかを確かめる
    TestNotify,
}

/// 日付だけを読む (YYYY-MM-DD。月と日は 1 桁でもよい)。
/// jiff の解析は時刻や時差の付いたものも通して黙って捨てるので、期限には使わない
fn parse_date(s: &str) -> std::result::Result<jiff::civil::Date, String> {
    const HELP: &str = "日付は YYYY-MM-DD の形で、実在する日にする";
    let c: Vec<&str> = s.split('-').collect();
    let [y, m, d] = c[..] else { return Err(HELP.into()) };
    let digits =
        |s: &str, len: std::ops::RangeInclusive<usize>| len.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    if !(digits(y, 4..=4) && digits(m, 1..=2) && digits(d, 1..=2)) {
        return Err(HELP.into());
    }
    let n = |s: &str| s.parse::<i16>().map_err(|_| HELP);
    jiff::civil::Date::new(n(y)?, n(m)? as i8, n(d)? as i8).map_err(|_| HELP.into())
}

fn main() {
    let cli = Cli::parse();
    util::setup_logging(cli.verbose);
    let code = real_main(&cli).unwrap_or_else(|e| {
        log::error!("{e:#}");
        exit::FAILED
    });
    std::process::exit(code);
}

fn print_item(id: &str, i: &Item, extra: &str) {
    let mark = if i.risk == Risk::Safe { "作り直せる" } else { "要確認　　" };
    println!("{id:>5} {:>9}  {mark}  {}  {}{extra}", fmt_size(i.bytes), i.title, clean_text(&i.target));
    println!("{:19}{}。{}", "", i.why, i.note);
}

fn real_main(cli: &Cli) -> Result<i32> {
    const DEFAULT: &str = "/etc/cacheops/config.yaml";
    let cfg = match &cli.config {
        Some(p) => Config::load(p)?,
        None if std::fs::exists(DEFAULT)? => Config::load(DEFAULT)?,
        None => Config::default(),
    };
    let now = now_ts();
    let today = local_date(now);
    match &cli.cmd {
        Cmd::Check { json } => {
            let o = scan::scan(&cfg, now, &[])?;
            if *json {
                let items: Vec<_> = o.found.iter().map(|f| &f.item).collect();
                println!("{}", serde_json::json!({"items": items, "warnings": o.warnings, "done": o.done}));
            } else {
                o.found.iter().for_each(|f| print_item("-", &f.item, ""));
                let total = o.found.iter().map(|f| f.item.bytes).sum();
                println!("{} 件・計 {}", o.found.len(), fmt_size(total));
                o.warnings.iter().for_each(|w| eprintln!("警告: {}", clean_text(w)));
            }
            Ok(if o.warnings.is_empty() { exit::OK } else { exit::INCOMPLETE })
        }
        Cmd::Run { dry_run } => {
            util::set_mode(if *dry_run { Mode::DryRun } else { Mode::Live });
            load_secrets(&cfg);
            let (mut store, _lock) = pipeline::open_store(&cfg)?;
            pipeline::run(&cfg, &mut store, &RunOpts { dry_run: *dry_run, now })
        }
        Cmd::List => {
            let (store, _lock) = pipeline::open_store(&cfg)?;
            let rows = store.open_items()?;
            for r in &rows {
                let kept = match r.keep_until.as_deref().filter(|_| r.kept(&today)) {
                    Some("") => format!("  [保留 {}]", clean_text(&r.keep_reason)),
                    Some(u) => format!("  [保留 {u} まで {}]", clean_text(&r.keep_reason)),
                    None => String::new(),
                };
                print_item(&format!("#{}", r.id), &r.item, &kept);
            }
            println!("{} 件・計 {}", rows.len(), fmt_size(rows.iter().map(|r| r.item.bytes).sum()));
            Ok(exit::OK)
        }
        Cmd::Clean { ids, execute } => {
            util::set_mode(if *execute { Mode::Live } else { Mode::DryRun });
            let (store, _lock) = pipeline::open_store(&cfg)?;
            pipeline::clean(&cfg, &store, ids, *execute, now)
        }
        Cmd::Keep { ids, until, reason, clear } => {
            util::set_mode(Mode::Live);
            let (store, _lock) = pipeline::open_store(&cfg)?;
            for id in ids {
                if store.get(*id)?.is_none() {
                    bail!("#{id} という提案はない");
                }
            }
            let until = (!clear).then(|| until.map(|d| d.to_string()).unwrap_or_default());
            for id in ids {
                store.keep(*id, until.as_deref(), reason)?;
                println!("#{id} {}", if *clear { "保留をやめた" } else { "保留にした" });
            }
            Ok(exit::OK)
        }
        Cmd::History => {
            let (store, _lock) = pipeline::open_store(&cfg)?;
            let local = |at: &str| util::parse_iso(at).map(|t| util::local(t, "%Y-%m-%d %H:%M:%S")).unwrap_or_default();
            if let Some((at, mode, result)) = store.last_run()? {
                let at = local(&at);
                println!("直近の実行: {at} [{mode}] {result}");
            }
            for (at, mode, id, target, bytes, actor, result) in store.deletions(50)? {
                let at = local(&at);
                let (target, result) = (clean_text(&target), clean_text(&result));
                println!("{at} [{mode}] #{id} {} {target} ({actor}) {result}", fmt_size(bytes));
            }
            Ok(exit::OK)
        }
        Cmd::TestNotify => {
            util::set_mode(Mode::Test);
            load_secrets(&cfg);
            let text = format!("[{}] cacheops から {} の通知の確認", Mode::Test.label(), slack::esc(&cfg.host()));
            slack::send(&cfg.notify, &serde_json::json!({ "text": text }))?;
            println!("送った");
            Ok(exit::OK)
        }
    }
}

fn load_secrets(cfg: &Config) {
    if cfg.secrets_file.is_empty() {
        return;
    }
    if let Some(m) = util::loose_secret_mode(&cfg.secrets_file) {
        log::warn!("{} を持ち主以外も読み書きできる ({m:o})。chmod 600 にする", cfg.secrets_file);
    }
    util::load_env_file(&cfg.secrets_file);
}
