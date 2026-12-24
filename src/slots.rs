//! Which build result a planted control's command belongs to.
//!
//! Every control of a package builds with the same Cargo features (`mutant`), so all of them share one fingerprint
//! slot of Cargo's, and the arguments that tell them apart come after `--`, which Cargo does not see. After a command
//! that exits 0 the slot is fresh: Cargo would replay it for the next control, exit 0, with nothing verified. So the
//! slot is forgotten: before every command, whatever an earlier or killed run left (`Slot::take`), and after every
//! exit 0 the one slot that build made (`Slot::forget`). No source file is touched, and every other slot stays, so
//! clean builds are still cache hits afterwards.
//!
//! A slot is a directory `.fingerprint/<package>-<16 hex digits>/` under `<target>/<profile>/`,
//! `<target>/<triple>/<profile>/` or, for `cargo verus focus`, the same below `<target>/verus-partial/`. Its
//! `lib-*.json` records the features. If Cargo changes that layout no slot is found, which is an error, never a verdict.

use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result};

/// The one Cargo feature every package with planted controls declares.
pub const SWITCH: &str = "mutant";

/// A package's mutant slot, held by one command: other commands of this process and of other processes on the same
/// target directory wait. Dropping it lets the next one in.
pub struct Slot<'a> {
    target: &'a Path,
    package: &'a str,
    _process: File,
    _threads: MutexGuard<'static, ()>,
}

impl<'a> Slot<'a> {
    /// Waits for the slot of `package` under `target` and forgets what is in it.
    pub fn take(target: &'a Path, package: &'a str) -> Result<Slot<'a>> {
        fs::create_dir_all(target).with_context(|| format!("creating {}", target.display()))?;
        let path = target.join(format!(".verus-mutants-slot-{package}.lock"));
        // The file lock keeps other processes out; the mutex the other threads of this one, on every platform.
        let threads = threads_lock(&path)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let locking = || format!("locking {}", path.display());
        let process = File::options()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(locking)?;
        match process.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                eprintln!("planted   waiting for another run's control of {package}");
                process.lock().with_context(locking)?;
            }
            Err(TryLockError::Error(error)) => return Err(error).with_context(locking),
        }
        let slot = Slot {
            target,
            package,
            _process: process,
            _threads: threads,
        };
        for left in slot.filled()? {
            forget(&left)?;
        }
        Ok(slot)
    }

    /// After the command exited 0: forgets the slot its build made. Any other number than one means this build is
    /// not where it is looked for, so nothing is known about it: an error, and nothing is deleted.
    pub fn forget(&self) -> Result<(), String> {
        let filled = self.filled().map_err(|error| format!("{error:#}"))?;
        let [made] = filled.as_slice() else {
            let found: Vec<_> = filled.iter().map(|d| d.display().to_string()).collect();
            return Err(format!(
                "the command exited 0 and left {} slots of {} with features = [\"{SWITCH}\"] under {}, expected 1: \
                 no verdict, nothing deleted {found:?}",
                filled.len(),
                self.package,
                self.target.display()
            ));
        };
        forget(made).map_err(|error| format!("{error:#}"))
    }

    /// The package's slots whose build had the switch on, and no other feature.
    fn filled(&self) -> Result<Vec<PathBuf>> {
        let mut filled = Vec::new();
        for slot in slots(self.target, self.package)? {
            if built_with_switch(&slot)? {
                filled.push(slot);
            }
        }
        Ok(filled)
    }
}

fn threads_lock(path: &Path) -> &'static Mutex<()> {
    static LOCKS: Mutex<BTreeMap<PathBuf, &'static Mutex<()>>> = Mutex::new(BTreeMap::new());
    let mut locks = LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    locks
        .entry(path.to_path_buf())
        .or_insert_with(|| Box::leak(Box::default()))
}

fn forget(slot: &Path) -> Result<()> {
    match fs::remove_dir_all(slot) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(error).with_context(|| format!("forgetting {}", slot.display()))
        }
        _ => Ok(()),
    }
}

/// The directories `<package>-<16 hex digits>` of every `.fingerprint/` one to three levels below `target`. The hash is
/// matched in full: `app-*` would also be `app-more-<hash>`.
fn slots(target: &Path, package: &str) -> Result<Vec<PathBuf>> {
    let ours = |slot: &PathBuf| {
        slot.file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix(package)?.strip_prefix('-'))
            .is_some_and(|hash| {
                hash.len() == 16 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
    };
    let mut found = Vec::new();
    let mut level = vec![target.to_path_buf()];
    for _ in 0..3 {
        let mut below = Vec::new();
        for parent in &level {
            for directory in directories(parent)? {
                let prints = directory.join(".fingerprint");
                if prints.is_dir() {
                    // A profile's directory: its thousands of build outputs hold no other profile.
                    found.extend(directories(&prints)?.into_iter().filter(ours));
                } else {
                    below.push(directory);
                }
            }
        }
        level = below;
    }
    found.sort();
    Ok(found)
}

/// The directories in `at`, none if it is not there.
fn directories(at: &Path) -> Result<Vec<PathBuf>> {
    let reading = || format!("reading {}", at.display());
    let entries = match fs::read_dir(at) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries.with_context(reading)?,
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.with_context(reading)?;
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            found.push(entry.path());
        }
    }
    Ok(found)
}

/// Whether Cargo's record of the slot's library build names the switch as its only feature.
fn built_with_switch(slot: &Path) -> Result<bool> {
    let reading = || format!("reading {}", slot.display());
    let entries = match fs::read_dir(slot) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        entries => entries.with_context(reading)?,
    };
    for entry in entries {
        let path = entry.with_context(reading)?.path();
        let record = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("lib-") && name.ends_with(".json"));
        // A record that cannot be read names no features: the slot is then not found, which is no verdict.
        let features = || -> Option<Vec<String>> {
            let record: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(&path).ok()?).ok()?;
            serde_json::from_str(record.get("features")?.as_str()?).ok()
        };
        if record && features().is_some_and(|features| features == [SWITCH]) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(target: &Path, slot: &str, features: &str) -> PathBuf {
        let slot = target.join(slot);
        fs::create_dir_all(&slot).unwrap();
        fs::write(slot.join("lib-app"), "hash").unwrap();
        let record = serde_json::json!({ "rustc": 1, "features": features });
        fs::write(slot.join("lib-app.json"), record.to_string()).unwrap();
        slot
    }

    const PARTIAL: &str = "verus-partial/debug/.fingerprint/app-74e35847b3566e81";

    #[test]
    fn only_the_switchs_slots_of_the_package_itself_are_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path();
        let kept = [
            build(target, "debug/.fingerprint/app-0123456789abcdef", "[]"),
            build(
                target,
                "debug/.fingerprint/app-1123456789abcdef",
                r#"["mutant", "std"]"#,
            ),
            // Another package whose name starts the same, and names that are no hash.
            build(
                target,
                "debug/.fingerprint/app-more-0123456789abcdef",
                r#"["mutant"]"#,
            ),
            build(
                target,
                "debug/.fingerprint/app-0123456789abcde",
                r#"["mutant"]"#,
            ),
            build(
                target,
                "debug/.fingerprint/app-0123456789abcdeg",
                r#"["mutant"]"#,
            ),
        ];
        let left = [
            build(target, PARTIAL, r#"["mutant"]"#),
            build(
                target,
                "debug/.fingerprint/app-2123456789abcdef",
                r#"["mutant"]"#,
            ),
            build(
                target,
                "x86_64-unknown-linux-gnu/release/.fingerprint/app-3123456789abcdef",
                r#"["mutant"]"#,
            ),
            build(
                target,
                "verus-partial/x86_64-unknown-linux-gnu/debug/.fingerprint/app-4123456789abcdef",
                r#"["mutant"]"#,
            ),
        ];
        let slot = Slot::take(target, "app").unwrap();
        for d in &kept {
            assert!(d.is_dir(), "{}", d.display());
        }
        for d in &left {
            assert!(!d.exists(), "the leftover {}", d.display());
        }
        let made = build(target, PARTIAL, r#"["mutant"]"#);
        slot.forget().unwrap();
        assert!(!made.exists());
        assert!(kept.iter().all(|d| d.is_dir()));
    }

    /// No slot (Cargo's layout changed, or the build directory is elsewhere) or two is no verdict.
    #[test]
    fn anything_but_one_slot_is_refused_and_nothing_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let slot = Slot::take(dir.path(), "app").unwrap();
        let why = slot.forget().unwrap_err();
        assert!(why.contains("left 0 slots of app"), "{why}");
        // A record that is cut off says nothing.
        let one = build(dir.path(), PARTIAL, r#"["mutant"]"#);
        fs::write(one.join("lib-app.json"), "{").unwrap();
        assert!(slot.forget().unwrap_err().contains("left 0 slots"));
        build(dir.path(), PARTIAL, r#"["mutant"]"#);
        let two = build(
            dir.path(),
            "debug/.fingerprint/app-0123456789abcdef",
            r#"["mutant"]"#,
        );
        let why = slot.forget().unwrap_err();
        assert!(why.contains("left 2 slots of app"), "{why}");
        assert!(one.is_dir() && two.is_dir());
    }

    /// One command at a time per package, whoever asks; another package does not wait.
    #[test]
    fn a_second_command_of_the_package_waits_for_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let held = Slot::take(dir.path(), "app").unwrap();
        let _other = Slot::take(dir.path(), "app-more").unwrap();
        // Another process: a lock of its own on the same file.
        let file = File::open(dir.path().join(".verus-mutants-slot-app.lock")).unwrap();
        assert!(matches!(file.try_lock(), Err(TryLockError::WouldBlock)));
        std::thread::scope(|scope| {
            let (sender, taken) = std::sync::mpsc::channel();
            let target = dir.path();
            scope.spawn(move || {
                let _slot = Slot::take(target, "app").unwrap();
                sender.send(()).unwrap();
            });
            let wait = std::time::Duration::from_millis(200);
            assert!(taken.recv_timeout(wait).is_err(), "the slot was held");
            drop(held);
            taken.recv().unwrap();
        });
        assert!(file.try_lock().is_ok(), "released with the slot");
    }
}
