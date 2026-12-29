//! 毎日の実行 (検出 → 状態 DB → 通知) と、番号で承認されたものの削除

use crate::config::Config;
use crate::refs::in_use;
use crate::scan::{self, Action, Found};
use crate::slack::{self, Disk, Report};
use crate::store::{Row, Store};
use crate::util::{Mode, clean_text, fmt_size, local_date, parse_duration, run_cmd};
use crate::{fsx, scan::Outcome};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 終了コード。監視で分かるよう、正常以外は 0 にしない
pub mod exit {
    pub const OK: i32 = 0;
    /// 通知を送れなかった (次回また送る)、または消せなかったものがある
    pub const PARTIAL: i32 = 1;
    /// 実行そのものが失敗した (設定の誤り・状態 DB が開けないなど)
    pub const FAILED: i32 = 2;
    /// 調べられなかった範囲がある
    pub const INCOMPLETE: i32 = 3;
}

/// 検出と削除が同時に動かないようにするロック。
/// ファイルを閉じるだけだと、別のスレッドが起動中の子プロセスに fd が複製されている間は外れないので、明示的に外す
pub struct Lock(std::fs::File);

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = rustix::fs::flock(&self.0, rustix::fs::FlockOperation::Unlock);
    }
}

/// 状態 DB を開く。戻り値の Lock を持っている間、ほかの cacheops は状態 DB を開けない
pub fn open_store(cfg: &Config) -> Result<(Store, Lock)> {
    let dir = Path::new(&cfg.data_dir);
    if !dir.is_dir() {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .with_context(|| format!("{} を作れない (sudo が要る)", dir.display()))?;
    }
    let lock = std::fs::File::create(dir.join("lock"))
        .with_context(|| format!("{} に書けない (sudo が要る)", dir.display()))?;
    if rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).is_err() {
        bail!("ほかの cacheops が動いている");
    }
    let lock = Lock(lock);
    Ok((Store::open(&dir.join("state.db"))?, lock))
}

fn disks(cfg: &Config) -> Vec<Disk> {
    let mut seen = vec![];
    let mut v = vec![];
    let homes = scan::homes(cfg);
    let fixed = ["/", "/var", "/var/log", "/var/lib/docker", "/tmp"].map(PathBuf::from);
    for p in fixed.into_iter().chain(homes) {
        if let Some((percent, free, id)) = fsx::disk(&p)
            && !seen.contains(&id)
        {
            seen.push(id);
            v.push(Disk { path: p.to_string_lossy().into_owned(), percent, free });
        }
    }
    v
}

pub struct RunOpts {
    pub dry_run: bool,
    pub now: i64,
}

pub fn run(cfg: &Config, store: &mut Store, o: &RunOpts) -> Result<i32> {
    let mode = if o.dry_run { Mode::DryRun } else { Mode::Live };
    let today = local_date(o.now);
    let Outcome { found, warnings, done } = scan::scan(cfg, o.now, &[])?;
    let items: Vec<_> = found.into_iter().map(|f| f.item).collect();
    store.update(&items, &done, o.now)?;

    let n = &cfg.notify;
    let due = store.due(parse_duration(&n.remind_every)?, o.now, &today)?;
    let gone = if n.report_resolved { store.gone_pending()? } else { vec![] };
    let open: Vec<Row> = store.open_items()?.into_iter().filter(|r| !r.kept(&today)).collect();
    let rp = Report {
        mode,
        host: cfg.host(),
        date: today,
        open: (open.len(), open.iter().map(|r| r.item.bytes).sum()),
        due,
        gone,
        disks: disks(cfg),
        warnings,
    };
    let mut code = if rp.warnings.is_empty() { exit::OK } else { exit::INCOMPLETE };
    for w in &rp.warnings {
        log::warn!("{w}");
    }
    let result;
    if !n.enabled || (rp.is_empty() && n.quiet_when_empty) {
        result = "通知なし".to_string();
    } else {
        let payload = slack::render(n, &rp);
        if o.dry_run {
            println!("{}", serde_json::to_string_pretty(&payload)?);
            result = "表示だけ".into();
        } else {
            match slack::send(n, &payload) {
                Ok(()) => {
                    // 件数の上限で載らなかったものは、次回に回す
                    let shown = &rp.due[..rp.due.len().min(n.max_items.max(1))];
                    store.mark_notified(shown, &rp.gone, o.now)?;
                    result = format!("通知 {} 件", shown.len());
                }
                Err(e) => {
                    log::error!("{e:#}");
                    result = format!("通知に失敗: {e:#}");
                    code = exit::PARTIAL;
                }
            }
        }
    }
    log::info!("未対応 {} 件・計 {} / {result}", rp.open.0, fmt_size(rp.open.1));
    store.record_run(mode, &result, o.now)?;
    Ok(code)
}

/// sudo を使った人の名前 (記録用)
fn actor() -> String {
    std::env::var("SUDO_USER").or_else(|_| std::env::var("USER")).map(|s| clean_text(&s)).unwrap_or_default()
}

/// 使用中のものを外す。消してよいものが残らなければ Err (理由)
fn drop_in_use(f: &mut Found) -> std::result::Result<Vec<String>, String> {
    let Action::Remove(targets) = &mut f.action else { return Ok(vec![]) };
    let paths: Vec<PathBuf> = targets.iter().map(|t| t.path.clone()).collect();
    let u = in_use(&paths, f.project.as_deref());
    let mut notes: Vec<String> =
        u.by.iter().map(|(p, who)| format!("使用中なので残す: {} (プロセス {who})", p.display())).collect();
    if u.unknown > 0 {
        if rustix::process::geteuid().is_root() {
            return Err(format!("使用中かを確かめられないプロセスが {} 個ある", u.unknown));
        }
        notes.push(format!("ほかの利用者のプロセス {} 個は確かめられない (sudo で実行すると確かめる)", u.unknown));
    }
    targets.retain(|t| !u.by.iter().any(|(p, _)| *p == t.path));
    if targets.is_empty() {
        return Err(notes.join(" / "));
    }
    Ok(notes)
}

fn execute(f: &Found) -> Result<()> {
    match &f.action {
        Action::Run(a) => run_cmd(a, Duration::from_secs(1800)).map(|_| ()),
        Action::Remove(v) => {
            let errs: Vec<String> = v.iter().filter_map(|t| fsx::remove(t).err()).map(|e| e.to_string()).collect();
            if !errs.is_empty() {
                bail!("{} 件中 {} 件を消せない: {}", v.len(), errs.len(), errs[..errs.len().min(3)].join(" / "));
            }
            Ok(())
        }
    }
}

/// 番号で指定された提案を検出し直し、まだ候補のものだけを消す。execute でなければ表示だけ
pub fn clean(cfg: &Config, store: &Store, ids: &[i64], go: bool, now: i64) -> Result<i32> {
    let mode = if go { Mode::Live } else { Mode::DryRun };
    let today = local_date(now);
    let mut rows: Vec<Row> = vec![];
    for id in ids {
        match store.get(*id)? {
            None => bail!("#{id} という提案はない (cacheops list で確かめる)"),
            Some(r) if r.kept(&today) => bail!("#{id} は保留中 (cacheops keep {id} --clear で外す)"),
            Some(r) if !rows.iter().any(|x| x.id == r.id) => rows.push(r),
            _ => {}
        }
    }
    let mut scopes: Vec<String> = rows.iter().map(|r| r.item.scope.clone()).collect();
    scopes.sort();
    scopes.dedup();
    let fresh = scan::scan(cfg, now, &scopes)?;
    let tag = mode.label();
    for w in &fresh.warnings {
        println!("[{tag}] 警告: {}", clean_text(w));
    }
    let (mut code, mut total) = (exit::OK, 0);
    for r in &rows {
        let Some(mut f) = fresh.found.iter().find(|f| f.item.key() == r.item.key()).cloned() else {
            println!(
                "[{tag}] #{} もう候補ではない (消えた・使われ始めた・条件から外れた): {}",
                r.id,
                clean_text(&r.item.target)
            );
            continue;
        };
        println!("[{tag}] #{} {}  {}  {}", r.id, fmt_size(f.item.bytes), f.item.title, clean_text(&f.item.target));
        println!("        {}。{}", f.item.why, f.item.note);
        match drop_in_use(&mut f) {
            Ok(notes) => notes.iter().for_each(|n| println!("        {}", clean_text(n))),
            Err(e) => {
                println!("        消さない: {}", clean_text(&e));
                code = exit::PARTIAL;
                continue;
            }
        }
        match &f.action {
            Action::Run(a) => println!("        実行するコマンド: {}", a.join(" ")),
            Action::Remove(v) => {
                for t in v.iter().take(20) {
                    println!("        消す: {}", clean_text(&t.path.to_string_lossy()));
                }
                if v.len() > 20 {
                    println!("        …ほか {} 件", v.len() - 20);
                }
            }
        }
        if !go {
            store.record_deletion(mode, r, f.item.bytes, &actor(), "表示だけ", now)?;
            total += f.item.bytes;
            continue;
        }
        let res = execute(&f);
        let text = res.as_ref().map(|_| "消した".to_string()).unwrap_or_else(|e| format!("{e:#}"));
        store.record_deletion(mode, r, f.item.bytes, &actor(), &text, now)?;
        println!("        {}", clean_text(&text));
        if res.is_ok() {
            store.mark_gone(r.id)?;
            total += f.item.bytes;
        } else {
            code = exit::PARTIAL;
        }
    }
    if go {
        println!("[{tag}] 計 {} を消した", fmt_size(total));
    } else {
        println!("[{tag}] 計 {}。まだ何も消していない。消すには --execute を付ける", fmt_size(total));
    }
    Ok(code)
}
