//! 候補が使われていないかの確認。
//! 検出のとき: systemd のユニット・cron・コマンドの置き場のリンクから参照されていれば提案しない。
//! 消す直前: 開いているプロセスがあれば消さない。

use std::fs;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const MAX_FILE: u64 = 1 << 20;

/// 参照元の一覧 (参照元のファイル, 中身かリンクの先)
#[derive(Default)]
pub struct Refs {
    texts: Vec<(PathBuf, String)>,
}

/// text の中に dir そのものか dir の下を指すパスがあるか。/a/app は /a/app2 や /a/app-old には一致しない
pub fn mentions(text: &str, dir: &str) -> bool {
    text.match_indices(dir).any(|(i, _)| {
        let next = text[i + dir.len()..].chars().next();
        !next.is_some_and(|c| c.is_alphanumeric() || "-_.".contains(c))
    })
}

fn read_text(p: &Path) -> std::io::Result<String> {
    // 利用者のディレクトリも読むので、FIFO で止まらないようにする
    let f = fs::OpenOptions::new().read(true).custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32).open(p)?;
    if !f.metadata()?.is_file() {
        return Ok(String::new());
    }
    let mut b = vec![];
    f.take(MAX_FILE).read_to_end(&mut b)?;
    Ok(String::from_utf8_lossy(&b).into_owned())
}

impl Refs {
    pub fn load(homes: &[PathBuf], system: bool, warnings: &mut Vec<String>) -> Refs {
        let mut r = Refs::default();
        if system {
            for d in [
                "/etc/systemd/system",
                "/etc/systemd/user",
                "/usr/local/lib/systemd",
                "/etc/crontab",
                "/etc/cron.d",
                "/etc/cron.hourly",
                "/etc/cron.daily",
                "/etc/cron.weekly",
                "/etc/cron.monthly",
                "/etc/init.d",
                "/etc/rc.local",
                "/var/spool/cron",
            ] {
                r.add(Path::new(d), None, 3, true, warnings);
            }
            for d in ["/usr/local/bin", "/usr/local/sbin"] {
                r.add(Path::new(d), None, 1, false, warnings);
            }
        }
        for h in homes {
            r.add(&h.join(".config/systemd/user"), Some(h), 3, true, warnings);
            for d in ["bin", ".local/bin", ".cargo/bin"] {
                r.add(&h.join(d), Some(h), 1, false, warnings);
            }
        }
        r
    }

    /// contents が false なら、リンクの先だけを見る (コマンドの置き場)
    fn add(&mut self, p: &Path, home: Option<&Path>, depth: usize, contents: bool, warnings: &mut Vec<String>) {
        let Ok(m) = fs::symlink_metadata(p) else { return };
        if m.is_symlink()
            && let Ok(t) = fs::read_link(p)
        {
            let abs = p.parent().unwrap_or(Path::new("/")).join(t);
            self.texts.push((p.into(), abs.to_string_lossy().into_owned()));
            if let Ok(c) = fs::canonicalize(&abs) {
                self.texts.push((p.into(), c.to_string_lossy().into_owned()));
            }
        }
        if m.is_dir() {
            match fs::read_dir(p) {
                Ok(d) if depth > 0 => {
                    d.flatten().for_each(|e| self.add(&e.path(), home, depth - 1, contents, warnings))
                }
                Ok(_) => {}
                Err(e) => warnings.push(format!("参照元を読めない: {}: {e}", p.display())),
            }
        } else if contents {
            match read_text(p) {
                Ok(mut t) => {
                    if let Some(h) = home {
                        let h = h.to_string_lossy();
                        t = t
                            .replace("%h", &h)
                            .replace("${HOME}", &h)
                            .replace("$HOME", &h)
                            .replace("~/", &format!("{h}/"));
                    }
                    self.texts.push((p.into(), t));
                }
                // 切れたリンクなど
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => warnings.push(format!("参照元を読めない: {}: {e}", p.display())),
            }
        }
    }

    /// dir を参照しているファイル
    pub fn find(&self, dir: &Path) -> Option<&Path> {
        let d = dir.to_string_lossy();
        self.texts.iter().find(|(_, t)| mentions(t, &d)).map(|(p, _)| p.as_path())
    }
}

/// 使用中の確認の結果
#[derive(Debug, Default)]
pub struct InUse {
    /// 使われているパスと、使っているプロセス ("pid 名前")
    pub by: Vec<(PathBuf, String)>,
    /// 権限がなくて確かめられなかったプロセスの数
    pub unknown: usize,
}

const RUNTIMES: [&str; 3] = ["node", "bun", "deno"];

/// paths の下を作業ディレクトリ・実行ファイル・開いているファイル・引数に持つプロセス。
/// project (node_modules の親) は、そこで動いている node などがあれば使用中とみなす
pub fn in_use(paths: &[PathBuf], project: Option<&Path>) -> InUse {
    let mut r = InUse::default();
    let me = std::process::id();
    let under = |p: &Path| paths.iter().filter(|t| p.starts_with(t)).cloned().collect::<Vec<_>>();
    let Ok(procs) = fs::read_dir("/proc") else {
        r.unknown = 1;
        return r;
    };
    for e in procs.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()).filter(|p| *p != me) else {
            continue;
        };
        let d = e.path();
        let link = |n: &str| fs::read_link(d.join(n));
        let denied =
            |r: &std::io::Result<PathBuf>| r.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
        let (cwd, exe) = (link("cwd"), link("exe"));
        let fds = fs::read_dir(d.join("fd"));
        let fd_denied = fds.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
        let cmd = fs::read(d.join("cmdline")).unwrap_or_default();
        let args: Vec<String> = cmd.split(|b| *b == 0).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        let runtime = exe
            .as_ref()
            .ok()
            .and_then(|p| p.file_name())
            .is_some_and(|n| RUNTIMES.iter().any(|x| n.to_string_lossy().starts_with(x)));
        let mut seen: Vec<PathBuf> = [&cwd, &exe].into_iter().flatten().cloned().collect();
        seen.extend(args.iter().filter(|a| a.starts_with('/')).map(PathBuf::from));
        let at_project = project.filter(|pj| runtime && seen.iter().any(|p| p.starts_with(pj)));
        seen.extend(fds.into_iter().flatten().flatten().filter_map(|f| fs::read_link(f.path()).ok()));
        let mut hit: Vec<PathBuf> = seen.iter().flat_map(|p| under(p)).collect();
        if at_project.is_some() {
            hit.extend(paths.iter().cloned());
        }
        hit.sort();
        hit.dedup();
        if !hit.is_empty() {
            let name = fs::read_to_string(d.join("comm")).unwrap_or_default();
            let who = format!("{pid} {}", crate::util::clean_text(name.trim()));
            r.by.extend(hit.into_iter().map(|p| (p, who.clone())));
        }
        if denied(&cwd) || denied(&exe) || fd_denied {
            r.unknown += 1;
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_boundaries() {
        assert!(mentions("ExecStart=/home/a/app/target/release/x", "/home/a/app"));
        assert!(mentions("WorkingDirectory=/home/a/app\n", "/home/a/app"));
        assert!(!mentions("ExecStart=/home/a/app-old/x /home/a/app2/y", "/home/a/app"));
    }

    #[test]
    fn units_and_links() {
        let d = tempfile::tempdir().unwrap();
        let h = d.path().canonicalize().unwrap();
        fs::create_dir_all(h.join(".config/systemd/user")).unwrap();
        fs::write(h.join(".config/systemd/user/a.service"), "ExecStart=%h/work/svc/target/release/a\n").unwrap();
        fs::create_dir_all(h.join(".local/bin")).unwrap();
        fs::create_dir_all(h.join("work/tool/target/release")).unwrap();
        fs::write(h.join("work/tool/target/release/t"), "").unwrap();
        std::os::unix::fs::symlink("../../work/tool/target/release/t", h.join(".local/bin/t")).unwrap();
        let r = Refs::load(std::slice::from_ref(&h), false, &mut vec![]);
        assert!(r.find(&h.join("work/svc")).is_some(), "ユーザーのユニット (%h)");
        assert!(r.find(&h.join("work/tool")).is_some(), "相対のリンク");
        assert!(r.find(&h.join("work/other")).is_none());
    }

    #[test]
    fn running_process_is_in_use() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().canonicalize().unwrap();
        assert!(in_use(std::slice::from_ref(&p), None).by.is_empty());
        let mut c = std::process::Command::new("sleep").arg("30").current_dir(&p).spawn().unwrap();
        let by = in_use(std::slice::from_ref(&p), None).by;
        c.kill().unwrap();
        c.wait().unwrap();
        assert_eq!(by.len(), 1, "{by:?}");
    }
}
