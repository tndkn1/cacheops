//! ファイルの計測と削除。どちらも開いたディレクトリの fd を起点に辿る。
//!
//! 利用者が書き換えられる場所を root で扱うので、パスの文字列では辿らない。openat2 でシンボリックリンクと
//! マウントの境界を拒み、調べてから消すまでの間にすり替えられても外のファイルに届かないようにする (ADR 0004)

// Stat の項目の型はアーキテクチャで違う (st_nlink は x86_64 で u64、aarch64 で u32) ので、変換を書いておく
#![allow(clippy::unnecessary_cast)]

use rustix::fs::{AtFlags, CWD, Dir, FileType, Mode, OFlags, ResolveFlags, Stat, openat2, statat, unlinkat};
use rustix::io::Errno;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

const MAX_DEPTH: usize = 128;
const DIR_FLAGS: OFlags =
    OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::CLOEXEC).union(OFlags::NOFOLLOW).union(OFlags::NONBLOCK);

/// 計測・削除をやめた理由
#[derive(Debug)]
pub enum Fail {
    /// 中に別のファイルシステムがマウントされている
    Mount(PathBuf),
    Denied(PathBuf),
    /// 件数か時間の上限
    Budget,
    Depth(PathBuf),
    /// 調べたときと別のものに変わっている
    Changed(PathBuf),
    Io(PathBuf, Errno),
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Fail::Mount(p) => write!(f, "中に別のファイルシステムがある: {}", p.display()),
            Fail::Denied(p) => write!(f, "権限がない: {}", p.display()),
            Fail::Budget => write!(f, "調べる件数か時間の上限に達した (scan.max_entries / scan.timeout)"),
            Fail::Depth(p) => write!(f, "階層が深すぎる: {}", p.display()),
            Fail::Changed(p) => write!(f, "調べたあとで別のものに変わった: {}", p.display()),
            Fail::Io(p, Errno::NOSYS) => write!(f, "openat2 が拒まれた (ENOSYS): {}", p.display()),
            Fail::Io(p, e) => write!(f, "{}: {e}", p.display()),
        }
    }
}

impl std::error::Error for Fail {}

fn fail(p: &Path, e: Errno) -> Fail {
    match e {
        Errno::XDEV | Errno::BUSY => Fail::Mount(p.into()),
        Errno::ACCESS | Errno::PERM => Fail::Denied(p.into()),
        e => Fail::Io(p.into(), e),
    }
}

/// openat2 が ENOSYS で拒まれるなら、その理由。使えるなら None。
///
/// ENOSYS はカーネルが古いときだけでなく、seccomp で塞がれたときにも返る。systemd の `RestrictSUIDSGID=yes` は
/// openat2 の引数を調べられないので、openat2 を丸ごと ENOSYS にする (ADR 0010)。どちらかをここで見分ける
pub fn openat2_blocked() -> Option<String> {
    match open_dir(Path::new("/")) {
        Err(Errno::NOSYS) => Some(nosys_reason(&rustix::system::uname().release().to_string_lossy())),
        _ => None,
    }
}

/// カーネルの版 (uname -r) から、openat2 の ENOSYS の理由を書く
pub fn nosys_reason(release: &str) -> String {
    let mut v = release.split(|c: char| !c.is_ascii_digit()).map(|n| n.parse::<u32>().ok());
    match (v.next().flatten(), v.next().flatten()) {
        (Some(a), Some(b)) if (a, b) < (5, 6) => {
            format!("openat2 が使えない (Linux 5.6 以上が要る。このカーネルは {release})。ファイルの範囲は調べていない")
        }
        (Some(_), Some(_)) => format!(
            "openat2 が拒まれた (ENOSYS)。カーネル {release} は対応しているので、seccomp で塞がれている (systemd なら RestrictSUIDSGID=yes が原因。ADR 0010)。ファイルの範囲は調べていない"
        ),
        _ => format!("openat2 が拒まれた (ENOSYS。カーネル {release})。ファイルの範囲は調べていない"),
    }
}

/// 絶対パスのディレクトリを開く。途中にシンボリックリンクがあれば失敗する
pub fn open_dir(p: &Path) -> Result<OwnedFd, Errno> {
    openat2(CWD, p, DIR_FLAGS, Mode::empty(), ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS)
}

/// fd の直下のディレクトリを開く。シンボリックリンクとマウントの境界は越えない
pub fn open_sub(fd: impl AsFd, name: &OsStr) -> Result<OwnedFd, Errno> {
    let r = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV;
    openat2(fd, name, DIR_FLAGS, Mode::empty(), r)
}

/// fd の直下の普通のファイルの先頭 max バイトを読む (FIFO やリンクは読まない)
pub fn read_file(fd: impl AsFd, name: &OsStr, max: u64) -> Option<Vec<u8>> {
    let r = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV;
    let f = openat2(fd, name, OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK, Mode::empty(), r).ok()?;
    let f = std::fs::File::from(f);
    f.metadata().ok().filter(|m| m.is_file())?;
    let mut b = vec![];
    f.take(max).read_to_end(&mut b).ok()?;
    Some(b)
}

pub fn lstat(fd: impl AsFd, name: &OsStr) -> Result<Stat, Errno> {
    statat(fd, name, AtFlags::SYMLINK_NOFOLLOW)
}

pub fn is_dir(st: &Stat) -> bool {
    FileType::from_raw_mode(st.st_mode) == FileType::Directory
}

pub fn is_file(st: &Stat) -> bool {
    FileType::from_raw_mode(st.st_mode) == FileType::RegularFile
}

pub fn mtime(st: &Stat) -> i64 {
    st.st_mtime as i64
}

/// mtime は展開したときに昔の日付になることがある (npm・cargo など) ので、ctime も見る
pub fn changed(st: &Stat) -> i64 {
    mtime(st).max(st.st_ctime as i64)
}

pub fn names(fd: impl AsFd) -> Result<Vec<OsString>, Errno> {
    let mut v = vec![];
    for e in Dir::read_from(fd)? {
        let e = e?;
        let n = e.file_name().to_bytes();
        if n != b"." && n != b".." {
            v.push(OsStr::from_bytes(n).to_os_string());
        }
    }
    v.sort();
    Ok(v)
}

/// 1 回の検出で調べる件数と時間の上限
pub struct Budget {
    left: u64,
    deadline: Instant,
}

impl Budget {
    pub fn new(entries: u64, time: std::time::Duration) -> Budget {
        Budget { left: entries, deadline: Instant::now() + time }
    }

    pub fn take(&mut self) -> Result<(), Fail> {
        if self.left == 0 || (self.left.is_multiple_of(256) && Instant::now() > self.deadline) {
            self.left = 0;
            return Err(Fail::Budget);
        }
        self.left -= 1;
        Ok(())
    }
}

/// 消す対象。dev と ino は、消す直前に同じものかを確かめるため
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub path: PathBuf,
    pub dev: u64,
    pub ino: u64,
}

/// 計測の合計。ハードリンクは、全てのリンクが対象の中にあるとき (= 消せば空くとき) だけ数える
#[derive(Default)]
pub struct Usage {
    single: u64,
    links: HashMap<(u64, u64), (u64, u64, u64)>,
    pub entries: u64,
    /// 中身の mtime / ctime の最も新しいもの
    pub newest: i64,
    /// ソケットがある (古くても、待ち受けているプロセスがいるかもしれない)
    pub socket: bool,
}

impl Usage {
    pub fn bytes(&self) -> u64 {
        self.single + self.links.values().filter(|(seen, n, _)| seen >= n).map(|(_, _, b)| b).sum::<u64>()
    }

    fn add(&mut self, st: &Stat, atime: bool) {
        let b = st.st_blocks as u64 * 512;
        if is_dir(st) || st.st_nlink <= 1 {
            self.single += b;
        } else {
            self.links.entry((st.st_dev as u64, st.st_ino as u64)).or_insert((0, st.st_nlink as u64, b)).0 += 1;
        }
        self.entries += 1;
        self.newest = self.newest.max(changed(st));
        self.socket |= FileType::from_raw_mode(st.st_mode) == FileType::Socket;
        if atime && !is_dir(st) {
            self.newest = self.newest.max(st.st_atime as i64);
        }
    }
}

/// parent の直下の name (ファイルかディレクトリ) を木ごと計測して u に足す。atime なら最後に読まれた時刻も見る
pub fn measure(
    parent: impl AsFd,
    name: &OsStr,
    path: &Path,
    atime: bool,
    u: &mut Usage,
    b: &mut Budget,
) -> Result<Target, Fail> {
    let st = lstat(&parent, name).map_err(|e| fail(path, e))?;
    b.take()?;
    u.add(&st, atime);
    if is_dir(&st) {
        let fd = open_sub(&parent, name).map_err(|e| fail(path, e))?;
        measure_in(&fd, path, atime, u, b, 1)?;
    }
    Ok(Target { path: path.into(), dev: st.st_dev as u64, ino: st.st_ino as u64 })
}

fn measure_in(fd: &OwnedFd, path: &Path, atime: bool, u: &mut Usage, b: &mut Budget, depth: usize) -> Result<(), Fail> {
    if depth > MAX_DEPTH {
        return Err(Fail::Depth(path.into()));
    }
    for n in names(fd).map_err(|e| fail(path, e))? {
        b.take()?;
        let p = path.join(&n);
        // 調べている間に消えたものは数えない
        let st = match lstat(fd, &n) {
            Err(Errno::NOENT) => continue,
            r => r.map_err(|e| fail(&p, e))?,
        };
        u.add(&st, atime);
        if is_dir(&st) {
            match open_sub(fd, &n) {
                Err(Errno::NOENT) => {}
                r => measure_in(&r.map_err(|e| fail(&p, e))?, &p, atime, u, b, depth + 1)?,
            }
        }
    }
    Ok(())
}

/// 対象を消す。調べたときと同じもの (dev・ino) でなければ消さない
pub fn remove(t: &Target) -> Result<(), Fail> {
    let (Some(dir), Some(name)) = (t.path.parent(), t.path.file_name()) else {
        return Err(Fail::Changed(t.path.clone()));
    };
    let parent = open_dir(dir).map_err(|e| fail(dir, e))?;
    let st = lstat(&parent, name).map_err(|e| fail(&t.path, e))?;
    let same = |s: &Stat| s.st_dev as u64 == t.dev && s.st_ino as u64 == t.ino;
    if !same(&st) {
        return Err(Fail::Changed(t.path.clone()));
    }
    if !is_dir(&st) {
        return unlinkat(&parent, name, AtFlags::empty()).map_err(|e| fail(&t.path, e));
    }
    let fd = open_sub(&parent, name).map_err(|e| fail(&t.path, e))?;
    if !same(&rustix::fs::fstat(&fd).map_err(|e| fail(&t.path, e))?) {
        return Err(Fail::Changed(t.path.clone()));
    }
    empty_dir(&fd, &t.path, 1)?;
    unlinkat(&parent, name, AtFlags::REMOVEDIR).map_err(|e| fail(&t.path, e))
}

fn empty_dir(fd: &OwnedFd, path: &Path, depth: usize) -> Result<(), Fail> {
    if depth > MAX_DEPTH {
        return Err(Fail::Depth(path.into()));
    }
    // Go のモジュールキャッシュのように、書き込みを外したディレクトリがある。自分のものなら戻してから消す
    let st = rustix::fs::fstat(fd).map_err(|e| fail(path, e))?;
    if st.st_mode & 0o200 == 0 && st.st_uid == rustix::process::geteuid().as_raw() {
        rustix::fs::fchmod(fd, Mode::RWXU).map_err(|e| fail(path, e))?;
    }
    for n in names(fd).map_err(|e| fail(path, e))? {
        let p = path.join(&n);
        let st = match lstat(fd, &n) {
            Err(Errno::NOENT) => continue,
            r => r.map_err(|e| fail(&p, e))?,
        };
        let flag = if is_dir(&st) {
            empty_dir(&open_sub(fd, &n).map_err(|e| fail(&p, e))?, &p, depth + 1)?;
            AtFlags::REMOVEDIR
        } else {
            AtFlags::empty()
        };
        match unlinkat(fd, &n, flag) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(e) => return Err(fail(&p, e)),
        }
    }
    Ok(())
}

/// ファイルシステムの (使用率 %, 空きバイト, 識別子)。使用率は df と同じ数え方
pub fn disk(p: &Path) -> Option<(u64, u64, (u64, u64))> {
    let s = rustix::fs::statvfs(p).ok()?;
    let used = s.f_blocks.saturating_sub(s.f_bfree);
    let total = used + s.f_bavail;
    if total == 0 {
        return None;
    }
    Some(((used * 100).div_ceil(total), s.f_bavail * s.f_frsize, (s.f_fsid, s.f_blocks)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::time::Duration;

    fn budget() -> Budget {
        Budget::new(100_000, Duration::from_secs(60))
    }

    fn target(p: &Path) -> (Target, Usage) {
        let mut u = Usage::default();
        let parent = open_dir(p.parent().unwrap()).unwrap();
        let t = measure(&parent, p.file_name().unwrap(), p, false, &mut u, &mut budget()).unwrap();
        (t, u)
    }

    fn tmp() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().canonicalize().unwrap();
        (d, p)
    }

    #[test]
    fn removes_tree_but_not_link_destinations() {
        let (_d, r) = tmp();
        fs::create_dir_all(r.join("cache/a/b")).unwrap();
        fs::write(r.join("cache/a/b/f"), vec![0; 10000]).unwrap();
        fs::create_dir(r.join("precious")).unwrap();
        fs::write(r.join("precious/keep"), "x").unwrap();
        symlink(r.join("precious"), r.join("cache/a/link")).unwrap();
        symlink(r.join("precious/keep"), r.join("cache/flink")).unwrap();
        fs::create_dir(r.join("cache/ro")).unwrap();
        fs::write(r.join("cache/ro/f"), "x").unwrap();
        fs::set_permissions(r.join("cache/ro"), fs::Permissions::from_mode(0o555)).unwrap();
        let (t, u) = target(&r.join("cache"));
        assert!(u.bytes() >= 10000);
        remove(&t).unwrap();
        assert!(!r.join("cache").exists());
        assert!(r.join("precious/keep").exists());
    }

    /// 調べたあとで対象や途中のディレクトリをリンクにすり替えられても、リンクの先は消えない
    #[test]
    fn swapped_paths_are_refused() {
        let (_d, r) = tmp();
        fs::create_dir_all(r.join("home/cache/x")).unwrap();
        fs::create_dir_all(r.join("precious/cache/x")).unwrap();
        fs::write(r.join("precious/cache/x/keep"), "x").unwrap();
        let (t, _) = target(&r.join("home/cache"));

        fs::rename(r.join("home/cache"), r.join("home/old")).unwrap();
        symlink(r.join("precious/cache"), r.join("home/cache")).unwrap();
        assert!(matches!(remove(&t), Err(Fail::Changed(_))));

        fs::rename(r.join("home"), r.join("home2")).unwrap();
        symlink(r.join("precious"), r.join("home")).unwrap();
        assert!(remove(&t).is_err());

        // 同じ名前の別のディレクトリに変わったとき
        fs::remove_file(r.join("home")).unwrap();
        fs::create_dir_all(r.join("home/cache")).unwrap();
        fs::write(r.join("home/cache/new"), "x").unwrap();
        assert!(matches!(remove(&t), Err(Fail::Changed(_))));
        assert!(r.join("home/cache/new").exists());
        assert!(r.join("precious/cache/x/keep").exists());
    }

    #[test]
    fn hard_links_count_only_when_freed() {
        let (_d, r) = tmp();
        fs::create_dir(r.join("c")).unwrap();
        fs::write(r.join("c/a"), vec![1; 1 << 20]).unwrap();
        fs::hard_link(r.join("c/a"), r.join("c/b")).unwrap();
        let once = target(&r.join("c")).1.bytes();
        assert!(((1 << 20)..(2 << 20)).contains(&once), "中だけのリンクは 1 回数える: {once}");
        fs::hard_link(r.join("c/a"), r.join("outside")).unwrap();
        assert!(target(&r.join("c")).1.bytes() < 1 << 20, "外にもリンクがあれば空かない");
    }

    #[test]
    fn nosys_reason_tells_old_kernel_from_seccomp() {
        assert!(nosys_reason("4.18.0-553.el8_10.x86_64").contains("Linux 5.6 以上が要る"));
        assert!(nosys_reason("5.4.0-150-generic").contains("Linux 5.6 以上が要る"));
        for r in ["5.6.0", "6.8.0-51-generic", "6.18.44-fc-v5796"] {
            assert!(nosys_reason(r).contains("RestrictSUIDSGID"), "{r}");
            assert!(!nosys_reason(r).contains("  "), "余分な空白: {r}");
        }
        assert!(nosys_reason("?").contains("ENOSYS"));
    }

    /// 同梱のユニットで RestrictSUIDSGID を有効にすると openat2 が塞がれ、ファイルの範囲を何も調べられない (ADR 0010)
    #[test]
    fn shipped_unit_does_not_block_openat2() {
        let unit = include_str!("../systemd/cacheops.service");
        for l in unit.lines().map(str::trim).filter(|l| !l.starts_with('#')) {
            if let Some(v) = l.strip_prefix("RestrictSUIDSGID=") {
                assert!(["no", "false", "0", "off"].contains(&v.trim()), "{l}");
            }
        }
        assert!(open_dir(Path::new("/")).is_ok(), "この試験の環境で openat2 が使えない");
        assert!(openat2_blocked().is_none());
    }

    #[test]
    fn budget_stops() {
        let (_d, r) = tmp();
        fs::create_dir(r.join("c")).unwrap();
        for i in 0..20 {
            fs::write(r.join(format!("c/{i}")), "").unwrap();
        }
        let parent = open_dir(&r).unwrap();
        let mut b = Budget::new(5, Duration::from_secs(60));
        let e = measure(&parent, OsStr::new("c"), &r.join("c"), false, &mut Usage::default(), &mut b);
        assert!(matches!(e, Err(Fail::Budget)));
    }
}
