//! 流れ全体: 検出 → 状態 DB → Slack (127.0.0.1 の偽の Webhook) → 番号での削除 → 片付いた報告。
//! ctime は過去にできないので、時刻のほうを進めて「古い」を作る。外へは接続しない

use cacheops::config::Config;
use cacheops::pipeline::{self, RunOpts, exit};
use cacheops::util::now_ts;
use serde_json::Value;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const DAY: i64 = 86400;
const TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n";

fn fake_slack(status: u16) -> (String, Arc<Mutex<Vec<Value>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/services/SECRET", l.local_addr().unwrap());
    let got = Arc::new(Mutex::new(vec![]));
    let g = got.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let mut s = s.unwrap();
            let mut buf = vec![];
            let mut tmp = [0u8; 65536];
            loop {
                let n = s.read(&mut tmp).unwrap_or(0);
                buf.extend_from_slice(&tmp[..n]);
                let text = String::from_utf8_lossy(&buf).into_owned();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let head = head.to_ascii_lowercase();
                    let len = head.lines().find_map(|l| l.strip_prefix("content-length:")).unwrap();
                    if body.len() >= len.trim().parse().unwrap() {
                        g.lock().unwrap().push(serde_json::from_str(body).unwrap());
                        break;
                    }
                }
                assert!(n > 0);
            }
            let _ = write!(s, "HTTP/1.1 {status} X\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        }
    });
    (url, got)
}

fn put(p: PathBuf, size: usize) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, vec![b'x'; size]).unwrap();
}

struct Env {
    _d: tempfile::TempDir,
    root: PathBuf,
    cfg: Config,
}

/// 状態 DB は使わない範囲 (packages・docker・journal) を止めた設定で、小さな木を作る
fn env(var: &str) -> Env {
    let d = tempfile::tempdir().unwrap();
    let r = d.path().canonicalize().unwrap();
    let h = r.join("home");
    const M: usize = 1 << 20;
    put(h.join(".npm/_cacache/blob"), 2 * M);
    put(h.join(".cache/someapp/x"), 2 * M);
    put(h.join(".cache/huggingface/token"), 2 * M);
    // 使っていない / サービスが使っている / 印のない target
    for p in ["old", "svc", "notag"] {
        put(h.join(format!("work/{p}/Cargo.toml")), 1);
        put(h.join(format!("work/{p}/src/main.rs")), 1);
        put(h.join(format!("work/{p}/target/release/bin")), 2 * M);
    }
    fs::write(h.join("work/old/target/CACHEDIR.TAG"), TAG).unwrap();
    fs::write(h.join("work/svc/target/CACHEDIR.TAG"), TAG).unwrap();
    fs::create_dir_all(h.join(".config/systemd/user")).unwrap();
    fs::write(h.join(".config/systemd/user/s.service"), "ExecStart=%h/work/svc/target/release/bin\n").unwrap();
    put(h.join("work/web/package.json"), 1);
    put(h.join("work/web/node_modules/a/index.js"), 2 * M);
    put(h.join("work/photos/target/a.jpg"), 2 * M);
    put(r.join("log/syslog"), 2 * M);
    put(r.join("log/syslog.2.gz"), 2 * M);
    put(r.join("log/audit/audit.log.1"), 2 * M);
    put(r.join("tmp/work/a"), 2 * M);
    symlink(h.join("work/photos"), r.join("tmp/link")).unwrap();
    let y = format!(
        "host_label: test-01\ndata_dir: {0}/data\nsecrets_file: ''\n\
         scan: {{disable: [packages, docker, journal], min_size: 1M, homes: [{0}/home], log_dir: {0}/log, \
         tmp_dirs: [{0}/tmp], crash_dirs: [{0}/crash]}}\nnotify: {{webhook_env: {var}}}\n",
        r.display()
    );
    let mut cfg: Config = serde_saphyr::from_str(&y).unwrap();
    cfg.validate().unwrap();
    cfg.scan.skip_system_refs = true;
    Env { _d: d, root: r, cfg }
}

fn run(e: &Env, now: i64) -> i32 {
    let (mut s, _l) = pipeline::open_store(&e.cfg).unwrap();
    pipeline::run(&e.cfg, &mut s, &RunOpts { dry_run: false, now }).unwrap()
}

fn clean(e: &Env, ids: &[i64], go: bool, now: i64) -> i32 {
    let (s, _l) = pipeline::open_store(&e.cfg).unwrap();
    pipeline::clean(&e.cfg, &s, ids, go, now).unwrap()
}

fn open_count(e: &Env) -> usize {
    let (s, _l) = pipeline::open_store(&e.cfg).unwrap();
    s.open_items().unwrap().len()
}

fn id(e: &Env, target: &Path) -> i64 {
    let (s, _l) = pipeline::open_store(&e.cfg).unwrap();
    s.open_items().unwrap().iter().find(|r| Path::new(&r.item.target) == target).unwrap().id
}

fn set(var: &str, v: &str) {
    // SAFETY: 試験ごとに別の名前を使い、読むのはその試験だけ
    unsafe { std::env::set_var(var, v) };
}

#[test]
fn propose_approve_delete_report() {
    let (url, got) = fake_slack(200);
    set("T_FLOW", &url);
    let e = env("T_FLOW");
    let h = e.root.join("home");

    // 作ったばかりのものは何も提案しない
    assert_eq!(run(&e, now_ts()), exit::OK);
    assert!(got.lock().unwrap().is_empty());

    let now = now_ts() + 100 * DAY;
    assert_eq!(run(&e, now), exit::OK);
    let (s, l) = pipeline::open_store(&e.cfg).unwrap();
    let mut t: Vec<String> = s.open_items().unwrap().iter().map(|r| r.item.target.clone()).collect();
    drop((s, l));
    t.sort();
    let mut want: Vec<String> = [
        "home/.npm/_cacache",
        "home/.cache/someapp",
        "home/work/old/target",
        "home/work/web/node_modules",
        "log",
        "tmp",
    ]
    .iter()
    .map(|p| e.root.join(p).to_string_lossy().into_owned())
    .collect();
    want.sort();
    assert_eq!(t, want, "サービスが使うもの・印のない target・トークンのある場所は入らない");
    let text = got.lock().unwrap()[0].to_string();
    assert!(text.contains("[本番] 削除の提案 test-01") && text.contains("cacheops clean"), "{text}");

    // 次の日は同じものを知らせず、7 日後に催促する
    assert_eq!(run(&e, now + DAY), exit::OK);
    assert_eq!(got.lock().unwrap().len(), 1);
    assert_eq!(run(&e, now + 7 * DAY), exit::OK);
    assert!(got.lock().unwrap()[1].to_string().contains("未対応"));

    // --execute がなければ消えない
    let ids = [id(&e, &h.join("work/old/target")), id(&e, &e.root.join("log")), id(&e, &e.root.join("tmp"))];
    assert_eq!(clean(&e, &ids, false, now), exit::OK);
    assert!(h.join("work/old/target/release/bin").exists() && e.root.join("log/syslog.2.gz").exists());

    assert_eq!(clean(&e, &ids, true, now), exit::OK);
    assert!(!h.join("work/old/target").exists());
    assert!(!e.root.join("log/syslog.2.gz").exists() && !e.root.join("tmp/work").exists());
    for keep in ["home/work/old/src/main.rs", "log/syslog", "log/audit/audit.log.1", "home/work/photos/target/a.jpg"] {
        assert!(e.root.join(keep).exists(), "{keep}");
    }
    assert!(h.join("work/svc/target/release/bin").exists() && h.join(".npm/_cacache/blob").exists());
    let (s, l) = pipeline::open_store(&e.cfg).unwrap();
    let modes: Vec<String> = s.deletions(10).unwrap().into_iter().map(|d| d.1).collect();
    assert_eq!(modes, ["本番", "本番", "本番", "dry-run", "dry-run", "dry-run"]);
    drop((s, l));

    assert_eq!(run(&e, now + 8 * DAY), exit::OK);
    assert!(got.lock().unwrap()[2].to_string().contains("片付いた 3 件"));
}

/// 提案のあとで使われ始めたものは、番号を指定しても消さない
#[test]
fn revalidates_before_deleting() {
    let (url, _got) = fake_slack(200);
    set("T_REVAL", &url);
    let e = env("T_REVAL");
    let h = e.root.join("home");
    let now = now_ts() + 100 * DAY;
    run(&e, now);
    let old = id(&e, &h.join("work/old/target"));
    let web = id(&e, &h.join("work/web/node_modules"));
    let app = id(&e, &h.join(".cache/someapp"));

    // ユニットから参照された
    fs::write(
        h.join(".config/systemd/user/o.service"),
        format!("ExecStart={}/work/old/target/release/bin\n", h.display()),
    )
    .unwrap();
    assert_eq!(clean(&e, &[old], true, now), exit::OK);
    assert!(h.join("work/old/target/release/bin").exists());

    // 中のファイルを開いているプロセスがある
    let mut c = std::process::Command::new("sleep").arg("60").current_dir(h.join(".cache/someapp")).spawn().unwrap();
    let code = clean(&e, &[app], true, now);
    c.kill().unwrap();
    c.wait().unwrap();
    assert_eq!(code, exit::PARTIAL);
    assert!(h.join(".cache/someapp/x").exists());

    // 全体がリンクにすり替えられた
    fs::rename(h.join("work/web/node_modules"), h.join("work/web/real")).unwrap();
    symlink(h.join("work/photos"), h.join("work/web/node_modules")).unwrap();
    assert_eq!(clean(&e, &[web], true, now), exit::OK);
    assert!(h.join("work/photos/target/a.jpg").exists() && h.join("work/web/real/a/index.js").exists());

    // 保留にしたものと、ない番号
    let (s, _l) = pipeline::open_store(&e.cfg).unwrap();
    s.keep(app, Some(""), "使う").unwrap();
    assert!(pipeline::clean(&e.cfg, &s, &[app], true, now).is_err());
    assert!(pipeline::clean(&e.cfg, &s, &[9999], true, now).is_err());
    assert!(h.join(".cache/someapp/x").exists());
}

#[test]
fn failed_notification_is_retried_without_leaking_url() {
    let (bad, _) = fake_slack(500);
    set("T_RETRY", &bad);
    let e = env("T_RETRY");
    let now = now_ts() + 100 * DAY;
    assert_eq!(run(&e, now), exit::PARTIAL);
    set("T_RETRY", "http://127.0.0.1:1/services/SECRET");
    assert_eq!(run(&e, now), exit::PARTIAL);
    let (s, l) = pipeline::open_store(&e.cfg).unwrap();
    assert!(!s.last_run().unwrap().unwrap().2.contains("SECRET"));
    drop((s, l));
    let (url, got) = fake_slack(200);
    set("T_RETRY", &url);
    assert_eq!(run(&e, now + DAY), exit::OK);
    assert_eq!(got.lock().unwrap().len(), 1);
}

#[test]
fn send_errors_hide_the_webhook() {
    let n = cacheops::config::Notify { webhook_env: "T_HIDE".into(), ..Default::default() };
    for u in [
        "http://127.0.0.1:1/services/SECRET",
        "https://bad host/services/SECRET",
        "http://example.com/SECRET",
        "x SECRET",
    ] {
        set("T_HIDE", u);
        let e = format!("{:#}", cacheops::slack::send(&n, &Value::Null).unwrap_err());
        assert!(!e.contains("SECRET") && !e.contains("127.0.0.1"), "{e}");
    }
}

/// 調べられなかった範囲のものを「片付いた」にしない
#[test]
fn incomplete_scan_does_not_resolve() {
    let (url, _got) = fake_slack(200);
    set("T_INC", &url);
    let mut e = env("T_INC");
    let now = now_ts() + 100 * DAY;
    run(&e, now);
    let before = open_count(&e);
    e.cfg.scan.max_entries = 3;
    assert_eq!(run(&e, now + DAY), exit::INCOMPLETE);
    assert_eq!(open_count(&e), before);
}

#[test]
fn file_names_cannot_mention_or_break_out() {
    assert_eq!(cacheops::slack::esc("<!channel>\n&"), "&lt;!channel&gt;?&amp;");
}

/// 古くても動いているものの置き場 (tmux・X・snap・systemd) は、一時ファイルとして提案しない
#[test]
fn live_tmp_entries_are_not_proposed() {
    let e = env("T_TMP");
    let t = e.root.join("tmp");
    fs::create_dir(t.join("tmux-1000")).unwrap();
    let _s = std::os::unix::net::UnixListener::bind(t.join("tmux-1000/default")).unwrap();
    for p in [".X0-lock", "snap-private-tmp/snap.x/a", "systemd-private-1/tmp/a", "tmux-1000/log"] {
        put(t.join(p), 2 << 20);
    }
    let o = cacheops::scan::scan(&e.cfg, now_ts() + 100 * DAY, &["tmp".into()]).unwrap();
    let cacheops::scan::Action::Remove(v) = &o.found[0].action else { panic!() };
    let got: Vec<_> = v.iter().map(|x| x.path.clone()).collect();
    assert_eq!(got, [t.join("work")]);
}

#[test]
fn lock_is_exclusive_and_released_even_if_inherited() {
    let e = env("T_LOCK");
    let held = pipeline::open_store(&e.cfg).unwrap();
    assert!(pipeline::open_store(&e.cfg).is_err());
    // 子プロセスに fd が複製された状態を作る
    let lock = fs::canonicalize(e.root.join("data/lock")).unwrap();
    let fd = fs::read_dir("/proc/self/fd")
        .unwrap()
        .flatten()
        .find(|f| fs::read_link(f.path()).is_ok_and(|p| p == lock))
        .unwrap();
    let n: i32 = fd.file_name().to_str().unwrap().parse().unwrap();
    // SAFETY: held が開いている間だけ借りる
    let copy = unsafe { std::os::fd::BorrowedFd::borrow_raw(n) }.try_clone_to_owned().unwrap();
    drop(held);
    assert!(pipeline::open_store(&e.cfg).is_ok());
    drop(copy);
}
