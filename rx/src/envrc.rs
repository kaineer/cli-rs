//! Перечитывание окружения, если в каталоге запуска появился или изменился `.envrc`.
//!
//! Пока файл не менялся, команды наследуют окружение процесса `rx`
//! (его уже выставил direnv в шелле). После изменения следующие запуски
//! идут через `direnv exec`: он заново читает `.envrc` и, если файл
//! снова заблокирован, пишет про `direnv allow`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

pub struct Envrc {
    dir: PathBuf,
    path: PathBuf,
    /// mtime `.envrc` на момент последней проверки. `None` — файла не было.
    seen: Option<SystemTime>,
    /// Файл менялся с момента старта: команды запускать через direnv.
    updated: bool,
    warned_missing: bool,
}

impl Envrc {
    pub fn from_cwd() -> Self {
        let dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self::from_dir(dir)
    }

    pub fn from_dir(dir: PathBuf) -> Self {
        let path = dir.join(".envrc");
        let seen = mtime(&path);
        Self {
            dir,
            path,
            seen,
            updated: false,
            warned_missing: false,
        }
    }

    /// Если `.envrc` появился, изменился или исчез — один раз сообщает об этом.
    /// Дальше команды сами ходят в direnv, повторно статус не шумит.
    pub fn poll(&mut self) -> Option<&'static str> {
        let now = mtime(&self.path);
        if now == self.seen {
            return None;
        }
        self.seen = now;
        if self.updated {
            return None;
        }
        if !direnv_available() {
            if self.warned_missing {
                return None;
            }
            self.warned_missing = true;
            return Some(".envrc изменён, но direnv не найден");
        }
        self.updated = true;
        Some(".envrc обновлён — окружение перечитывается")
    }

    /// Каталог для `direnv exec`, если `.envrc` уже менялся.
    pub fn exec_dir(&self) -> Option<&Path> {
        self.updated.then_some(self.dir.as_path())
    }
}

/// `direnv exec <dir> <argv…>` — argv команды без обёртки.
pub fn prepend_exec(dir: &Path, argv: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = vec![
        "direnv".to_string(),
        "exec".to_string(),
        dir.display().to_string(),
    ];
    out.extend(argv);
    out
}

fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn direnv_available() -> bool {
    Command::new("direnv")
        .arg("version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rx-envrc-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn poll_ignores_untouched_envrc() {
        let dir = scratch("quiet");
        std::fs::write(dir.join(".envrc"), "export A=1\n").unwrap();
        let mut w = Envrc::from_dir(dir.clone());
        assert!(w.poll().is_none());
        assert!(w.exec_dir().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn poll_notices_created_envrc() {
        let dir = scratch("new");
        let mut w = Envrc::from_dir(dir.clone());
        assert!(w.poll().is_none());

        std::fs::write(dir.join(".envrc"), "export A=1\n").unwrap();
        let msg = w.poll().expect("должно заметить новый .envrc");
        assert!(msg.contains(".envrc"), "{msg}");

        if msg.contains("не найден") {
            assert!(w.exec_dir().is_none());
        } else {
            assert_eq!(w.exec_dir(), Some(dir.as_path()));
            // Повторная правка не шумит в статусе, но direnv остаётся включён.
            std::fs::write(dir.join(".envrc"), "export A=2\n").unwrap();
            assert!(w.poll().is_none());
            assert!(w.exec_dir().is_some());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn command_sees_updated_envrc() {
        let probe = Command::new("direnv")
            .arg("version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !probe.map(|s| s.success()).unwrap_or(false) {
            return;
        }

        let dir = scratch("exec");
        let xdg = dir.join("xdg");
        std::fs::create_dir_all(&xdg).unwrap();
        let proj = dir.join("proj");
        std::fs::create_dir_all(&proj).unwrap();

        let mut w = Envrc::from_dir(proj.clone());
        std::fs::write(proj.join(".envrc"), "export RX_FROM_ENVRC=two\n").unwrap();
        assert!(w.poll().is_some());
        let exec_dir = w
            .exec_dir()
            .expect("direnv есть, каталог должен включиться");

        let allow = Command::new("direnv")
            .arg("allow")
            .arg(proj.join(".envrc"))
            .env("XDG_DATA_HOME", &xdg)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(allow.success(), "direnv allow");

        let argv = prepend_exec(exec_dir, ["printenv".into(), "RX_FROM_ENVRC".into()]);
        let output = Command::new(&argv[0])
            .args(&argv[1..])
            .env("XDG_DATA_HOME", &xdg)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "two");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
