//! コマンドとしての振る舞い (引数の範囲・エラーに出す内容)

use cacheops::scan::{Item, Risk};
use std::path::Path;
use std::process::{Command, Output};

fn cacheops(cfg: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cacheops"))
        .arg("-c")
        .arg(cfg)
        .args(args)
        .envs(env.iter().copied())
        .output()
        .unwrap()
}

fn text(o: &Output) -> String {
    String::from_utf8_lossy(&[o.stdout.as_slice(), &o.stderr].concat()).into_owned()
}

/// 設定に誤って書いた秘密が、エラー (= journal) に残らない。誤りの場所は分かる
#[test]
fn config_errors_do_not_echo_input() {
    const M: &str = "DUMMY_MARKER";
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("c.yaml");
    for (y, at) in [
        ("host_label: a\nnotify:\n  webhook_url: DUMMY_MARKER\n  max_items: 5\n", "3 行"),
        ("host_label: DUMMY_MARKER\nnotify:\n  max_itmes: 5\n", "3 行"),
        ("notify:\n  max_itmes: 5\n  mention: DUMMY_MARKER\n", "2 行"),
        ("DUMMY_MARKER: 1\n", "1 行"),
        ("DUMMY_MARKER\n", "1 行"),
        ("notify: {max_items: DUMMY_MARKER}\n", "1 行"),
        ("notify: {enabled: DUMMY_MARKER}\n", "1 行"),
        ("notify: {webhook_env: \"DUMMY_MARKER\n", "1 行"),
        ("notify: !DUMMY_MARKER {}\nscan: *DUMMY_MARKER\n", "行"),
        ("DUMMY_MARKER: 1\nDUMMY_MARKER: 2\n", "行"),
        ("scan: {idle: DUMMY_MARKER}\n", "scan.idle"),
        ("scan: {idle: 1DUMMY_MARKER}\n", "scan.idle"),
        ("scan: {min_size: DUMMY_MARKER}\n", "scan.min_size"),
        ("notify: {remind_every: DUMMY_MARKER}\n", "notify.remind_every"),
        ("scan: {disable: [DUMMY_MARKER]}\n", "scan.disable"),
        ("scan: {homes: [DUMMY_MARKER]}\n", "scan"),
        ("notify: {webhook_env: \"https://hooks.example/DUMMY_MARKER\"}\n", "notify.webhook_env"),
    ] {
        std::fs::write(&p, y).unwrap();
        for args in [["check"].as_slice(), &["-v", "test-notify"]] {
            let o = cacheops(&p, args, &[("RUST_BACKTRACE", "1")]);
            let t = text(&o);
            assert_eq!(o.status.code(), Some(2), "{y:?}: {t}");
            assert!(!t.contains(M), "入力の値が出ている: {y:?}: {t}");
            assert!(t.contains(at), "場所が分からない: {y:?}: {t}");
        }
    }
}

/// 変数名の形をした秘密を notify.webhook_env に書いても、送信のエラーに残らない。変数の中身も出さない
#[test]
fn send_errors_do_not_echo_webhook_env() {
    const M: &str = "DUMMY_MARKER";
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("c.yaml");
    std::fs::write(&p, format!("notify: {{webhook_env: {M}}}\n")).unwrap();
    for (env, why) in [
        ([].as_slice(), "URL がない"),
        (&[(M, "")], "URL がない"),
        (&[(M, "http://hooks.invalid/DUMMY_VALUE")], "https にする"),
    ] {
        let o = cacheops(&p, &["-v", "test-notify"], &[env, &[("RUST_BACKTRACE", "1")]].concat());
        let t = text(&o);
        assert!(!o.status.success(), "{env:?}: {t}");
        assert!(!t.contains(M) && !t.contains("DUMMY_VALUE"), "入力の値が出ている: {env:?}: {t}");
        assert!(t.contains(why) && t.contains("notify.webhook_env"), "原因が分からない: {env:?}: {t}");
    }
}

#[test]
fn keep_until_accepts_only_dates() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("c.yaml");
    std::fs::write(&p, format!("data_dir: {}/data\n", d.path().display())).unwrap();
    std::fs::create_dir(d.path().join("data")).unwrap();
    let db = d.path().join("data/state.db");
    let item = Item {
        scope: "tmp".into(),
        kind: "tmp".into(),
        target: "/x".into(),
        title: "x".into(),
        bytes: 1,
        newest: 0,
        risk: Risk::Safe,
        why: String::new(),
        note: String::new(),
    };
    cacheops::store::Store::open(&db).unwrap().update(&[item], &[], 0).unwrap();
    let saved = || cacheops::store::Store::open(&db).unwrap().get(1).unwrap().unwrap().keep_until;

    // 期限は文字列で比べるので、桁を揃えて保存する
    for (arg, want) in [("2027-01-02", "2027-01-02"), ("2027-1-2", "2027-01-02"), ("2028-2-29", "2028-02-29")] {
        let o = cacheops(&p, &["keep", "1", "--until", arg], &[]);
        assert!(o.status.success(), "{arg}: {}", text(&o));
        assert_eq!(saved().as_deref(), Some(want));
    }
    for arg in [
        "20270102",
        "2027-01-02T23:00:00-08:00",
        "2027-01-02 23:00",
        "2027-02-29",
        "2027-13-01",
        "2027-0-1",
        "2027-001-02",
        "27-1-2",
        "-2027-1-2",
        "2027/01/02",
        "2027-01",
        "",
    ] {
        let o = cacheops(&p, &["keep", "1", &format!("--until={arg}")], &[]);
        assert_eq!(o.status.code(), Some(2), "{arg}: {}", text(&o));
        assert_eq!(saved().as_deref(), Some("2028-02-29"), "{arg}: 前の期限が変わった");
    }
}
