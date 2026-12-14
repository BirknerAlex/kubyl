use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};

/// How long to wait for a theme switch to finish writing before reading it.
const SETTLE: Duration = Duration::from_millis(120);

enum Message {
    Changed,
    Stop,
}

/// Keeps a background thread alive that calls back when the theme file may have changed.
/// Dropping it stops the thread.
pub struct OmarchyWatcher {
    tx: mpsc::Sender<Message>,
}

impl Drop for OmarchyWatcher {
    fn drop(&mut self) {
        self.tx.send(Message::Stop).ok();
    }
}

/// Calls `on_change` (on the watcher's thread, after the burst of events settles) whenever
/// something next to `colors_path` changes.
///
/// A theme switch replaces files and directories rather than editing them, while a hand edit
/// changes the file in place. So two directories are watched, both re-armed after every change:
/// the one above the theme (`…/omarchy/current`, which sees the theme directory being swapped) and
/// the theme directory itself (which sees `colors.toml` being rewritten). While `current` doesn't
/// exist yet the watch sits on the nearest existing ancestor, so installing Omarchy later works
/// without a restart. Nothing is read here: the callback decides what to do.
pub fn watch(colors_path: &Path, on_change: impl Fn() + Send + 'static) -> Option<OmarchyWatcher> {
    let theme = colors_path.parent()?.to_path_buf();
    let current = theme.parent()?.to_path_buf();
    let (tx, rx) = mpsc::channel();
    let event_tx = tx.clone();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if event.is_ok_and(|e| !e.kind.is_access()) {
            event_tx.send(Message::Changed).ok();
        }
    })
    .inspect_err(|err| tracing::warn!("not following the Omarchy theme: {err}"))
    .ok()?;

    let targets = [current, theme];
    let mut armed = arm(&mut watcher, &targets, Vec::new());
    std::thread::Builder::new()
        .name("omarchy-theme".into())
        .spawn(move || {
            while let Ok(Message::Changed) = rx.recv() {
                // Wait for the burst to settle; a Stop during it ends the thread too.
                loop {
                    match rx.recv_timeout(SETTLE) {
                        Ok(Message::Changed) => {}
                        Ok(Message::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        Err(mpsc::RecvTimeoutError::Timeout) => break,
                    }
                }
                armed = arm(&mut watcher, &targets, std::mem::take(&mut armed));
                on_change();
            }
        })
        .inspect_err(|err| tracing::warn!("not following the Omarchy theme: {err}"))
        .ok()?;
    Some(OmarchyWatcher { tx })
}

/// Watches the nearest existing ancestor of each target (itself when it exists) instead of
/// `previous`, and returns what is watched now. A replaced directory is a new inode, so a watch
/// on its predecessor is stale and gets set again even when the path is the same.
fn arm(
    watcher: &mut RecommendedWatcher,
    targets: &[PathBuf],
    previous: Vec<PathBuf>,
) -> Vec<PathBuf> {
    for dir in &previous {
        watcher.unwatch(dir).ok();
    }
    let mut armed: Vec<PathBuf> = Vec::new();
    for target in targets {
        let Some(dir) = target.ancestors().find(|path| path.is_dir()) else {
            continue;
        };
        if armed.iter().any(|a| a == dir) {
            continue;
        }
        match watcher.watch(dir, RecursiveMode::NonRecursive) {
            Ok(()) => armed.push(dir.to_path_buf()),
            Err(err) => tracing::warn!("not watching {}: {err}", dir.display()),
        }
    }
    armed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, channel};

    fn wait(rx: &Receiver<()>) -> bool {
        rx.recv_timeout(Duration::from_secs(5)).is_ok()
    }

    #[test]
    fn follows_a_theme_swap_and_a_late_install() {
        let root = tempfile::tempdir().unwrap();
        // Omarchy isn't installed yet: not even `omarchy/` exists.
        let current = root.path().join("omarchy/current");
        let colors = current.join("theme/colors.toml");
        let (tx, rx) = channel();
        let _watcher = watch(&colors, move || {
            tx.send(()).ok();
        })
        .expect("watcher starts");

        std::fs::create_dir_all(current.join("theme")).unwrap();
        std::fs::write(&colors, "accent = \"#ffffff\"").unwrap();
        assert!(wait(&rx), "creating the theme is noticed");
        while rx.recv_timeout(Duration::from_millis(400)).is_ok() {}

        // A theme switch moves a freshly written directory over the old one.
        let next = current.join("next-theme");
        std::fs::create_dir_all(&next).unwrap();
        std::fs::write(next.join("colors.toml"), "accent = \"#000000\"").unwrap();
        std::fs::remove_dir_all(current.join("theme")).unwrap();
        std::fs::rename(&next, current.join("theme")).unwrap();
        assert!(wait(&rx), "swapping the theme is noticed");
        while rx.recv_timeout(Duration::from_millis(400)).is_ok() {}

        // The watch was re-armed: a second swap is noticed as well.
        std::fs::write(current.join("theme.generation"), "2").unwrap();
        assert!(wait(&rx), "later changes are noticed too");
        while rx.recv_timeout(Duration::from_millis(400)).is_ok() {}

        // Rewriting the file inside the (new) theme directory is noticed as well.
        std::fs::write(&colors, "accent = \"#123456\"").unwrap();
        assert!(wait(&rx), "an in-place edit is noticed");
    }

    #[test]
    fn dropping_the_watcher_stops_callbacks() {
        let root = tempfile::tempdir().unwrap();
        let current = root.path().join("omarchy/current");
        std::fs::create_dir_all(current.join("theme")).unwrap();
        let (tx, rx) = channel();
        let watcher = watch(&current.join("theme/colors.toml"), move || {
            tx.send(()).ok();
        })
        .unwrap();
        drop(watcher);
        std::fs::write(current.join("theme.generation"), "1").unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(600)).is_err());
    }
}
