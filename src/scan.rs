//! 検出。読むだけで、何も消さない。
//! 範囲 (scope) ごとに調べ、最後まで調べられた範囲だけを done に入れる (調べ残しを「片付いた」と扱わないため)

use crate::config::{Config, SCOPES};
use crate::docker;
use crate::fsx::{self, Budget, Fail, Target, Usage, is_dir, is_file, lstat, measure, names, open_dir, open_sub};
use crate::refs::Refs;
use crate::util::{argv, fmt_size, fnmatch, has_cmd, parse_duration, parse_size};
use anyhow::Result;
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

const DEV_DEPTH: usize = 8;
const CACHEDIR_TAG: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    /// 取り直しか作り直しができる
    Safe,
    /// 元に戻せないものを含みうる。中身を確かめてから
    Caution,
}

/// 提案の内容。状態 DB にはこれだけを入れ、消し方は入れない (消すときは必ず検出し直す)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    pub scope: String,
    pub kind: String,
    /// 対象のパスか名前。kind と合わせて同じ提案かを見分ける
    pub target: String,
    pub title: String,
    pub bytes: u64,
    pub newest: i64,
    pub risk: Risk,
    pub why: String,
    pub note: String,
}

impl Item {
    pub fn key(&self) -> String {
        format!("{}|{}", self.kind, self.target)
    }
}

#[derive(Debug, Clone)]
pub enum Action {
    Remove(Vec<Target>),
    Run(Vec<String>),
}

#[derive(Debug, Clone)]
pub struct Found {
    pub item: Item,
    pub action: Action,
    /// 使用中かを合わせて確かめるプロジェクト (node_modules の親)
    pub project: Option<PathBuf>,
}

#[derive(Default)]
pub struct Outcome {
    pub found: Vec<Found>,
    pub warnings: Vec<String>,
    pub done: Vec<String>,
}

/// 場所の決まったキャッシュ (ホームからのパス, 名前)
const KNOWN: [(&str, &str); 13] = [
    (".npm/_cacache", "npm のキャッシュ"),
    (".cache/pip", "pip のキャッシュ"),
    (".cache/uv", "uv のキャッシュ"),
    (".cache/yarn", "yarn のキャッシュ"),
    (".cache/composer", "composer のキャッシュ"),
    (".cargo/registry/cache", "cargo の取得済みクレート"),
    (".cargo/registry/src", "cargo の展開済みソース"),
    (".cache/go-build", "Go のビルドキャッシュ"),
    ("go/pkg/mod", "Go のモジュールキャッシュ"),
    (".gradle/caches", "Gradle のキャッシュ"),
    (".nuget/packages", "NuGet のキャッシュ"),
    (".cache/ms-playwright", "Playwright のブラウザ"),
    // huggingface の直下にはトークンがあるので hub だけ
    (".cache/huggingface/hub", "Hugging Face のモデル"),
];

struct Limits {
    min: u64,
    large: u64,
    idle: i64,
    logs_idle: i64,
    journal_max: u64,
    tmp_idle: i64,
    crash_idle: i64,
}

struct Ctx<'a> {
    cfg: &'a Config,
    now: i64,
    l: Limits,
    budget: Budget,
    refs: Refs,
    out: Outcome,
    /// 今の範囲を最後まで調べられたか
    complete: bool,
}

/// 調べるホーム。設定がなければ /etc/passwd の root と UID 1000 以上
pub fn homes(cfg: &Config) -> Vec<PathBuf> {
    let raw: Vec<String> = if cfg.scan.homes.is_empty() {
        std::fs::read_to_string("/etc/passwd").map(|t| passwd_homes(&t)).unwrap_or_default()
    } else {
        cfg.scan.homes.clone()
    };
    // ホームまでのリンク (/home → /data/home など) は管理者が置いたものなので、ここだけ解決する
    let mut v: Vec<PathBuf> = raw
        .iter()
        .filter_map(|h| std::fs::canonicalize(h).ok())
        .filter(|p| p.is_dir() && p.parent().is_some())
        .collect();
    v.sort();
    v.dedup();
    v
}

fn passwd_homes(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| {
            let c: Vec<&str> = l.split(':').collect();
            let uid: u32 = c.get(2)?.parse().ok()?;
            let home = *c.get(5)?;
            ((uid == 0 || uid >= 1000) && uid != 65534 && home.starts_with('/')).then(|| home.to_string())
        })
        .collect()
}

/// only の範囲 (空なら全部) を調べる
pub fn scan(cfg: &Config, now: i64, only: &[String]) -> Result<Outcome> {
    let s = &cfg.scan;
    let homes = homes(cfg);
    let mut out = Outcome::default();
    // openat2 が塞がれていると、ファイルの範囲は場所ごとに同じ警告が並ぶだけになる。1 件にまとめて飛ばす
    let blocked = fsx::openat2_blocked();
    if let Some(w) = &blocked {
        out.warnings.push(w.clone());
    }
    let refs = Refs::load(&homes, !s.skip_system_refs, &mut out.warnings);
    let mut c = Ctx {
        cfg,
        now,
        l: Limits {
            min: parse_size(&s.min_size)?,
            large: parse_size(&s.large)?,
            idle: parse_duration(&s.idle)?,
            logs_idle: parse_duration(&s.logs_idle)?,
            journal_max: parse_size(&s.journal_max)?,
            tmp_idle: parse_duration(&s.tmp_idle)?,
            crash_idle: parse_duration(&s.crash_idle)?,
        },
        budget: Budget::new(s.max_entries, Duration::from_secs(parse_duration(&s.timeout)? as u64)),
        refs,
        out,
        complete: true,
    };
    for scope in SCOPES {
        if s.disable.iter().any(|d| d == scope) || (!only.is_empty() && !only.iter().any(|o| o == scope)) {
            continue;
        }
        // docker はソケットで調べるので openat2 は要らない。ほかは done に入れない (調べ残しを片付いたと扱わない)
        if blocked.is_some() && scope != "docker" {
            continue;
        }
        log::debug!("{scope} を調べる");
        c.complete = true;
        match scope {
            "packages" => c.packages(),
            "user-cache" => homes.iter().for_each(|h| c.user_cache(h)),
            "dev" => c.dev(&homes),
            "docker" => c.docker(),
            "journal" => c.journal(),
            "logs" => c.logs(),
            "tmp" => c.tmp(),
            _ => c.crash(),
        }
        if c.complete {
            c.out.done.push(scope.into());
        }
    }
    let mut out = c.out;
    out.found.retain(|f| !s.exclude.iter().any(|x| fnmatch(&f.item.target, x)));
    out.found.sort_by(|a, b| b.item.bytes.cmp(&a.item.bytes).then_with(|| a.item.key().cmp(&b.item.key())));
    out.warnings.dedup();
    Ok(out)
}

impl Ctx<'_> {
    fn excluded(&self, p: &Path) -> bool {
        let p = p.to_string_lossy();
        self.cfg.scan.exclude.iter().any(|x| fnmatch(&p, x))
    }

    fn warn(&mut self, e: impl std::fmt::Display) {
        self.complete = false;
        let w = e.to_string();
        if !self.out.warnings.contains(&w) {
            self.out.warnings.push(w);
        }
    }

    /// ディレクトリを開く。ないとき・リンクのときは黙って飛ばす
    fn open(&mut self, p: &Path) -> Option<OwnedFd> {
        match open_dir(p) {
            Ok(f) => Some(f),
            Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => None,
            Err(e) => {
                self.warn(if e == Errno::ACCESS { Fail::Denied(p.into()) } else { Fail::Io(p.into(), e) });
                None
            }
        }
    }

    fn list(&mut self, fd: &OwnedFd, p: &Path) -> Vec<std::ffi::OsString> {
        names(fd).unwrap_or_else(|e| {
            self.warn(Fail::Io(p.into(), e));
            vec![]
        })
    }

    /// 計測する。調べられなければ警告にして None (提案しない)
    fn measure(&mut self, fd: &OwnedFd, name: &OsStr, path: &Path, atime: bool, u: &mut Usage) -> Option<Target> {
        match measure(fd, name, path, atime, u, &mut self.budget) {
            Ok(t) => Some(t),
            Err(Fail::Io(_, Errno::NOENT)) => None,
            // マウントは消せないので候補にしないだけで、調べ残しではない
            Err(Fail::Mount(p)) => {
                log::debug!("別のファイルシステムがあるので候補にしない: {}", p.display());
                None
            }
            Err(e) => {
                self.warn(e);
                None
            }
        }
    }

    fn days(&self, newest: i64) -> i64 {
        (self.now - newest).max(0) / 86400
    }

    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        scope: &str,
        kind: &str,
        path: &Path,
        title: &str,
        u: &Usage,
        risk: Risk,
        why: String,
        note: &str,
        action: Action,
    ) {
        self.out.found.push(Found {
            item: Item {
                scope: scope.into(),
                kind: kind.into(),
                target: path.to_string_lossy().into_owned(),
                title: title.into(),
                bytes: u.bytes(),
                newest: u.newest,
                risk,
                why,
                note: note.into(),
            },
            action,
            project: None,
        });
    }

    // -------------------------------------------------------------- パッケージ管理
    fn packages(&mut self) {
        for (dir, ext, cmd, title) in [
            ("/var/cache/apt/archives", ".deb", ["apt-get", "clean"].as_slice(), "apt の取得済みパッケージ"),
            ("/var/cache/dnf", ".rpm", &["dnf", "clean", "packages"], "dnf の取得済みパッケージ"),
            ("/var/cache/libdnf5", ".rpm", &["dnf", "clean", "packages"], "dnf の取得済みパッケージ"),
        ] {
            if !has_cmd(cmd[0]) {
                continue;
            }
            let p = Path::new(dir);
            let mut u = Usage::default();
            let n = self.files(p, 4, &mut u, &|_, name, _| name.ends_with(ext)).len();
            if u.bytes() >= self.l.min {
                let why = format!("インストール済みか古いパッケージのファイル {n} 件");
                let a = Action::Run(argv(cmd));
                self.push("packages", "package-cache", p, title, &u, Risk::Safe, why, "必要になれば取り直す", a);
            }
        }
    }

    /// dir の下の、want に合う普通のファイルを集める
    fn files(
        &mut self,
        dir: &Path,
        depth: usize,
        u: &mut Usage,
        want: &dyn Fn(&Path, &str, i64) -> bool,
    ) -> Vec<Target> {
        let mut v = vec![];
        if let Some(fd) = self.open(dir) {
            self.files_in(&fd, dir, depth, u, want, &mut v);
        }
        v
    }

    fn files_in(
        &mut self,
        fd: &OwnedFd,
        dir: &Path,
        depth: usize,
        u: &mut Usage,
        want: &dyn Fn(&Path, &str, i64) -> bool,
        v: &mut Vec<Target>,
    ) {
        for n in self.list(fd, dir) {
            if let Err(e) = self.budget.take() {
                return self.warn(e);
            }
            let p = dir.join(&n);
            let Ok(st) = lstat(fd, &n) else { continue };
            if self.excluded(&p) {
                continue;
            }
            if is_dir(&st) && depth > 0 {
                match open_sub(fd, &n) {
                    Ok(s) => self.files_in(&s, &p, depth - 1, u, want, v),
                    Err(Errno::ACCESS) => self.warn(Fail::Denied(p)),
                    Err(_) => {}
                }
            } else if is_file(&st)
                && want(&p, &n.to_string_lossy(), fsx::changed(&st))
                && let Some(t) = self.measure(fd, &n, &p, false, u)
            {
                v.push(t);
            }
        }
    }

    // -------------------------------------------------------------- 利用者のキャッシュ
    fn user_cache(&mut self, home: &Path) {
        for (rel, title) in KNOWN {
            let p = home.join(rel);
            self.cache_dir(&p, title, true);
        }
        let dir = home.join(".cache");
        let Some(fd) = self.open(&dir) else { return };
        for n in self.list(&fd, &dir) {
            let p = dir.join(&n);
            // 決まった場所のもの (と、それを中に含むもの) は上で見ている
            if KNOWN.iter().any(|(rel, _)| home.join(rel).starts_with(&p)) {
                continue;
            }
            self.cache_dir(&p, "アプリのキャッシュ", false);
        }
    }

    fn cache_dir(&mut self, p: &Path, title: &str, known: bool) {
        if self.excluded(p) {
            return;
        }
        let (Some(dir), Some(name)) = (p.parent(), p.file_name()) else { return };
        let Some(fd) = self.open(dir) else { return };
        if !lstat(&fd, name).is_ok_and(|s| is_dir(&s)) {
            return;
        }
        let mut u = Usage::default();
        let Some(t) = self.measure(&fd, name, p, false, &mut u) else { return };
        let idle = self.now - u.newest >= self.l.idle;
        if u.socket || u.bytes() < self.l.min || !(idle || known && u.bytes() >= self.l.large) {
            return;
        }
        let why = if idle {
            format!("{} 日間更新がない", self.days(u.newest))
        } else {
            format!("使っているが {} を超えた", fmt_size(self.l.large))
        };
        let (kind, risk, note) = if known {
            ("known-cache", Risk::Safe, "必要になれば取り直すか作り直す")
        } else {
            ("app-cache", Risk::Caution, "作り直せるはずの場所だが、アプリによっては設定や認証情報を置く")
        };
        self.push("user-cache", kind, p, title, &u, risk, why, note, Action::Remove(vec![t]));
    }

    // -------------------------------------------------------------- 開発の生成物
    fn dev(&mut self, homes: &[PathBuf]) {
        let extra = self.cfg.scan.dev_roots.iter().filter_map(|r| std::fs::canonicalize(r).ok());
        let mut roots: Vec<PathBuf> = homes.iter().cloned().chain(extra).collect();
        roots.sort();
        roots.dedup();
        let known: Vec<PathBuf> = homes.iter().flat_map(|h| KNOWN.iter().map(|(rel, _)| h.join(rel))).collect();
        // 他の根の下にある根は 2 度見ない
        let all = roots.clone();
        roots.retain(|r| !all.iter().any(|o| o != r && r.starts_with(o)));
        for r in roots {
            let Some(fd) = self.open(&r) else { continue };
            let mut py = (Usage::default(), vec![]);
            self.dev_dir(&fd, &r, 0, &known, &mut py);
            let (u, targets) = py;
            if u.bytes() >= self.l.min {
                let why = format!("{} 日以上更新がない __pycache__ が {} 個", self.l.idle / 86400, targets.len());
                let a = Action::Remove(targets);
                self.push(
                    "dev",
                    "pycache",
                    &r,
                    "Python のバイトコード",
                    &u,
                    Risk::Safe,
                    why,
                    "実行すると作り直される",
                    a,
                );
            }
        }
    }

    fn dev_dir(&mut self, fd: &OwnedFd, dir: &Path, depth: usize, known: &[PathBuf], py: &mut (Usage, Vec<Target>)) {
        let list = self.list(fd, dir);
        let has = |n: &str| list.iter().any(|x| x == n);
        for n in &list {
            if let Err(e) = self.budget.take() {
                return self.warn(e);
            }
            let p = dir.join(n);
            if !lstat(fd, n).is_ok_and(|s| is_dir(&s)) || self.excluded(&p) || known.contains(&p) {
                continue;
            }
            let sub = match open_sub(fd, n) {
                Ok(s) => s,
                Err(Errno::ACCESS) => {
                    self.warn(Fail::Denied(p));
                    continue;
                }
                Err(_) => continue, // 別のファイルシステム・消えたもの
            };
            let name = n.to_string_lossy();
            let tagged =
                fsx::read_file(&sub, OsStr::new("CACHEDIR.TAG"), 64).is_some_and(|b| b.starts_with(CACHEDIR_TAG));
            let venv = lstat(&sub, OsStr::new("pyvenv.cfg")).is_ok();
            if venv {
                continue; // 手で入れたパッケージがありうる
            }
            if name == "__pycache__" {
                let mut u = Usage::default();
                if self.measure(fd, n, &p, false, &mut u).is_some()
                    && self.now - u.newest >= self.l.idle
                    && let Some(t) = self.measure(fd, n, &p, false, &mut py.0)
                {
                    py.1.push(t);
                }
            } else if name == "target" && tagged && has("Cargo.toml") {
                self.artifact(fd, dir, &list, n, "cargo-target", "Rust のビルド生成物", "cargo build で作り直す");
            } else if name == "node_modules" {
                if has("package.json") {
                    self.artifact(
                        fd,
                        dir,
                        &list,
                        n,
                        "node-modules",
                        "Node.js の依存パッケージ",
                        "npm ci などで入れ直す",
                    );
                }
            } else if tagged {
                self.artifact(
                    fd,
                    dir,
                    &list,
                    n,
                    "tagged-cache",
                    "キャッシュ (CACHEDIR.TAG の印付き)",
                    "作ったツールが作り直す",
                );
            } else if !name.starts_with('.') && depth < DEV_DEPTH {
                self.dev_dir(&sub, &p, depth + 1, known, py);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn artifact(
        &mut self,
        fd: &OwnedFd,
        dir: &Path,
        siblings: &[std::ffi::OsString],
        n: &OsStr,
        kind: &str,
        title: &str,
        note: &str,
    ) {
        let p = dir.join(n);
        let used = if kind == "tagged-cache" { &p } else { dir };
        if let Some(by) = self.refs.find(used) {
            log::info!("使われているので候補にしない: {} ({} から参照)", p.display(), by.display());
            return;
        }
        let mut u = Usage::default();
        let Some(t) = self.measure(fd, n, &p, false, &mut u) else { return };
        // 生成物が古くても、隣のソースを最近触っていれば作業中とみなす
        for s in siblings {
            if let Ok(st) = lstat(fd, s) {
                u.newest = u.newest.max(fsx::mtime(&st));
            }
        }
        if u.bytes() < self.l.min || self.now - u.newest < self.l.idle {
            return;
        }
        let why = format!("プロジェクトに {} 日間更新がない", self.days(u.newest));
        self.push("dev", kind, &p, title, &u, Risk::Safe, why, note, Action::Remove(vec![t]));
        if kind == "node-modules" {
            self.out.found.last_mut().unwrap().project = Some(dir.into());
        }
    }

    // -------------------------------------------------------------- Docker
    fn docker(&mut self) {
        if !has_cmd("docker") {
            return;
        }
        match docker::scan(self.now, self.l.idle, self.l.min) {
            Ok(v) => self.out.found.extend(v),
            Err(e) => self.warn(format!("docker を調べられない: {e:#}")),
        }
    }

    // -------------------------------------------------------------- ログ・一時ファイル
    fn journal(&mut self) {
        let p = Path::new("/var/log/journal");
        if !has_cmd("journalctl") {
            return;
        }
        let mut u = Usage::default();
        self.files(p, 2, &mut u, &|_, _, _| true);
        let total = u.bytes();
        let over = total.saturating_sub(self.l.journal_max);
        if over < self.l.min {
            return;
        }
        let why = format!("合計 {}。古いほうから消して {} まで減らす", fmt_size(total), fmt_size(self.l.journal_max));
        let vacuum = format!("--vacuum-size={}", self.l.journal_max);
        let a = Action::Run(argv(&["journalctl", "--rotate", &vacuum]));
        self.push(
            "journal",
            "journal",
            p,
            "systemd のログ (journal)",
            &u,
            Risk::Caution,
            why,
            "消したログは戻せない",
            a,
        );
        self.out.found.last_mut().unwrap().item.bytes = over;
    }

    fn logs(&mut self) {
        let dir = PathBuf::from(&self.cfg.scan.log_dir);
        let skip = [dir.join("journal"), dir.join("audit")];
        let before = self.now - self.l.logs_idle;
        let mut u = Usage::default();
        let v = self.files(&dir, 4, &mut u, &|p, name, t| {
            t <= before && is_rotated(name) && !skip.iter().any(|s| p.starts_with(s))
        });
        if u.bytes() >= self.l.min {
            let why = format!("ローテーションから {} 日以上たったログ {} 件", self.l.logs_idle / 86400, v.len());
            let note = "消したログは戻せない。監査などの保管期間を確かめる (audit/ は対象外)";
            self.push("logs", "rotated-logs", &dir, "古いログ", &u, Risk::Caution, why, note, Action::Remove(v));
        }
    }

    fn tmp(&mut self) {
        for d in self.cfg.scan.tmp_dirs.clone() {
            let dir = PathBuf::from(d);
            let Some(fd) = self.open(&dir) else { continue };
            let mut u = Usage::default();
            let mut v = vec![];
            for n in self.list(&fd, &dir) {
                let p = dir.join(&n);
                let name = n.to_string_lossy();
                // systemd と snap が分けた /tmp、X のロックとソケットの置き場
                if name.starts_with("systemd-private-")
                    || name == "snap-private-tmp"
                    || name.starts_with(".X") && name.ends_with("-lock")
                    || name.starts_with('.') && name.ends_with("-unix")
                {
                    continue;
                }
                let Ok(st) = lstat(&fd, &n) else { continue };
                if !(is_dir(&st) || is_file(&st)) || self.excluded(&p) {
                    continue;
                }
                // 新しいものを含む木は全体を残す。合計には古いものだけを足すので 2 度測る
                let mut one = Usage::default();
                if self.measure(&fd, &n, &p, true, &mut one).is_some()
                    && !one.socket
                    && self.now - one.newest >= self.l.tmp_idle
                    && let Some(t) = self.measure(&fd, &n, &p, true, &mut u)
                {
                    v.push(t);
                }
            }
            if u.bytes() >= self.l.min {
                let why = format!("{} 日以上使われていない {} 件", self.l.tmp_idle / 86400, v.len());
                let note = "誰かの作業ファイルかもしれない。中身を確かめる";
                self.push("tmp", "tmp", &dir, "古い一時ファイル", &u, Risk::Caution, why, note, Action::Remove(v));
            }
        }
    }

    fn crash(&mut self) {
        let before = self.now - self.l.crash_idle;
        for d in self.cfg.scan.crash_dirs.clone() {
            let dir = PathBuf::from(d);
            let mut u = Usage::default();
            let v = self.files(&dir, 1, &mut u, &|_, _, t| t <= before);
            if u.bytes() >= self.l.min {
                let why = format!("{} 日以上前のもの {} 件", self.l.crash_idle / 86400, v.len());
                let note = "障害の調査に使うなら残す";
                self.push("crash", "crash", &dir, "クラッシュダンプ", &u, Risk::Caution, why, note, Action::Remove(v));
            }
        }
    }
}

/// ローテーション済みのログの名前か (x.log.1、x.log.2.gz、x.log-20260101、x.gz、x.old)。書き込み中のログは含めない
fn is_rotated(name: &str) -> bool {
    let base = [".gz", ".xz", ".bz2", ".zst"].iter().find_map(|e| name.strip_suffix(e));
    if base.is_some() || name.ends_with(".old") {
        return true;
    }
    let digits =
        |s: &str, min: usize, max: usize| (min..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    name.rsplit_once('.').is_some_and(|(_, s)| digits(s, 1, 3))
        || name.rsplit_once('-').is_some_and(|(_, s)| digits(s, 8, 8))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotated_names() {
        for n in ["syslog.1", "auth.log.2.gz", "messages-20260101", "messages-20260101.gz", "Xorg.0.log.old"] {
            assert!(is_rotated(n), "{n}");
        }
        for n in ["syslog", "auth.log", "app-1.log", "postgresql-16-main.log", "data-2026", "x.20260101"] {
            assert!(!is_rotated(n), "{n}");
        }
    }

    #[test]
    fn homes_from_passwd() {
        let t = "root:x:0:0:root:/root:/bin/bash\ndaemon:x:1:1::/usr/sbin:/x\na:x:1000:1000::/home/a:/bin/sh\n\
                 nobody:x:65534:65534::/nonexistent:/x\nbroken\n";
        assert_eq!(passwd_homes(t), ["/root", "/home/a"]);
    }
}
