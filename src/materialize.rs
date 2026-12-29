use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use walkdir::WalkDir;

use crate::find;
use crate::model::{Campaign, Mutant};

/// **A private copy of the project for controls that edit its source.** Every file keeps its modification time, and the
/// commands build into the project's own target directory. Cargo names a workspace's packages by their paths inside the
/// workspace, so it finds each package that no control changes as built before, and nothing is written into the project's
/// own tree. The copy lies in the target directory and goes when it is dropped; what a killed run left there goes with the
/// next one.
///
/// Its path is the same in every run ([`free_place`]). From Verus 0.2026.12.27 on, with the cargo of its Rust, a crate that
/// Verus builds is fresh only in the directory it was built in: `cargo verus` has cargo track a variable whose name holds a
/// hash of the path of the crate's manifest. So what one copy built is built for the next one too, and the clean run of a
/// package's controls has to be in the copy: it builds what lies below the package, in its own time and not in a control's.
pub struct Copy {
    source: PathBuf,
    /// Whether a file that is put back gets a new time, so that the next build of the copy builds its package again.
    renewed: bool,
    /// Held while the copy is in use, so that no other run takes it for a leftover.
    _lock: fs::File,
}

impl Copy {
    pub fn of(root: &Path, target: &Path) -> Result<Copy> {
        let base = target.join("verus-mutants-sources");
        fs::create_dir_all(&base).with_context(|| format!("creating {}", base.display()))?;
        // Copies of before 0.20.1 had names of their own, each with its lock beside it.
        for entry in fs::read_dir(&base)? {
            let path = entry?.path();
            let left = path.extension().is_some_and(|e| e == "lock")
                && fs::File::open(&path).is_ok_and(|lock| lock.try_lock().is_ok());
            if left {
                remove_any(&path.with_extension(""))?;
                remove_any(&path)?;
            }
        }
        let (own, lock) = free_place(target, &base)?;
        // What a killed run left there.
        remove_any(&own)?;
        fs::create_dir(&own).with_context(|| format!("creating {}", own.display()))?;
        let copy = Copy {
            source: own,
            renewed: false,
            _lock: lock,
        };
        // The target directory may lie in the project under any name; the copy lies in it.
        let target = target.canonicalize()?;
        let kept = |entry: &walkdir::DirEntry| {
            let is_target = |path: &Path| path.canonicalize().is_ok_and(|path| path == target);
            let out = entry.file_type().is_dir() && is_target(entry.path());
            !excluded(root, entry.path()) && !out
        };
        let started = std::time::Instant::now();
        let mut files = Vec::new();
        for entry in WalkDir::new(root).into_iter().filter_entry(kept) {
            let entry = entry?;
            let own = copy.source.join(entry.path().strip_prefix(root)?);
            if entry.file_type().is_file() {
                files.push((entry, own));
            } else {
                copy_entry(&entry, &own)?;
            }
        }
        // Many small files: most of the time is waiting, so several are copied at once.
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
        let share = files.len().div_ceil(threads).max(1);
        std::thread::scope(|scope| {
            let parts: Vec<_> = files
                .chunks(share)
                .map(|part| {
                    scope.spawn(move || -> Result<()> {
                        for (entry, own) in part {
                            copy_entry(entry, own)?;
                            set_time(own, entry.metadata()?.modified()?)?;
                        }
                        Ok(())
                    })
                })
                .collect();
            for part in parts {
                part.join().expect("a copying thread panicked")?;
            }
            anyhow::Ok(())
        })?;
        eprintln!(
            "private copy: {} files in {:.1} s",
            files.len(),
            started.elapsed().as_secs_f64()
        );
        Ok(copy)
    }

    /// **A copy with a target directory of its own, inside it.** For controls that change a package their own package
    /// depends on: the build of that package holds the planted text, and so does each one between the two. In the project's
    /// target directory Cargo would later take them for clean builds, since the file it compares is as old as before. Here
    /// they go with the copy, and between two controls each file that was changed is newer than any build of it.
    pub fn apart(root: &Path, target: &Path) -> Result<(Copy, PathBuf)> {
        let mut copy = Copy::of(root, target)?;
        copy.renewed = true;
        let own = copy.source.join("target");
        fs::create_dir_all(&own).with_context(|| format!("creating {}", own.display()))?;
        Ok((copy, own))
    }

    /// Where the copy is, clean as long as no control runs in it.
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// Runs `work` in the copy with each file of `planted` holding its planted text, then puts the copy back as it was.
    pub fn with<T>(
        &self,
        planted: &BTreeMap<PathBuf, String>,
        work: impl FnOnce(&Path) -> Result<T>,
    ) -> Result<T> {
        let mut clean = Vec::new();
        for (file, text) in planted {
            let path = self.source.join(file);
            let time = fs::metadata(&path)?.modified()?;
            clean.push((path.clone(), fs::read(&path)?, time));
            fs::write(&path, text).with_context(|| format!("planting {}", path.display()))?;
        }
        let result = work(&self.source);
        for (path, bytes, time) in clean {
            fs::write(&path, bytes).with_context(|| format!("restoring {}", path.display()))?;
            if !self.renewed {
                set_time(&path, time)?;
            }
        }
        result
    }
}

/// Waits until no other run on `target` holds `name`, and holds it until the file is dropped.
pub fn turn(target: &Path, name: &str) -> Result<fs::File> {
    fs::create_dir_all(target).with_context(|| format!("creating {}", target.display()))?;
    let path = target.join(format!(".verus-mutants-{name}.lock"));
    let locking = || format!("locking {}", path.display());
    let file = fs::File::options()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(locking)?;
    file.lock().with_context(locking)?;
    Ok(file)
}

impl Drop for Copy {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.source);
    }
}

/// The first place for a copy below `base` that no other run on `target` holds: `run-0`, or `run-1` beside a run that has the
/// first, and so on. It is held until the file is dropped. The files stay: two runs must never lock two files of one name.
fn free_place(target: &Path, base: &Path) -> Result<(PathBuf, fs::File)> {
    for n in 0.. {
        let path = target.join(format!(".verus-mutants-copy-{n}.lock"));
        let file = fs::File::options()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("locking {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => return Ok((base.join(format!("run-{n}")), file)),
            Err(fs::TryLockError::WouldBlock) => {}
            Err(fs::TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("locking {}", path.display()));
            }
        }
    }
    unreachable!("there is always another number")
}

fn set_time(path: &Path, time: std::time::SystemTime) -> Result<()> {
    fs::File::options()
        .append(true)
        .open(path)
        .and_then(|file| file.set_modified(time))
        .with_context(|| format!("setting the time of {}", path.display()))
}

pub fn copy_project(source: &Path, destination: &Path) -> Result<()> {
    for entry in WalkDir::new(source)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| !excluded(source, entry.path()))
    {
        let entry = entry?;
        let relative = entry.path().strip_prefix(source)?;
        copy_entry(&entry, &destination.join(relative))?;
    }
    Ok(())
}

/// Copies one directory (itself alone), link or file to `target`.
fn copy_entry(entry: &walkdir::DirEntry, target: &Path) -> Result<()> {
    if entry.file_type().is_dir() {
        fs::create_dir_all(target)?;
    } else if entry.file_type().is_symlink() {
        let link = fs::read_link(entry.path())?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(link, target)?;
        #[cfg(not(unix))]
        anyhow::bail!("symlinked project inputs are not supported on this platform");
    } else {
        fs::copy(entry.path(), target)
            .with_context(|| format!("copying {}", entry.path().display()))?;
    }
    Ok(())
}

/// **Make `destination` a copy of the project at `source`, touching only what differs**: a file whose bytes already
/// match keeps its modification time (so a Cargo build of it stays fresh), a changed or new file is written, a
/// symlink is recreated when its target differs, and every file, link or directory the project no longer has is
/// removed (a stale file could add a workspace member or a module). The excluded directories (`.git`, `target`,
/// `.verus-mutants`) are neither copied nor removed.
pub fn sync_project(source: &Path, destination: &Path) -> Result<()> {
    fs::create_dir_all(destination)?;
    let mut keep = std::collections::BTreeSet::new();
    for entry in WalkDir::new(source)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| !excluded(source, entry.path()))
    {
        let entry = entry?;
        let relative = entry.path().strip_prefix(source)?.to_path_buf();
        let target = destination.join(&relative);
        keep.insert(relative);
        let existing = fs::symlink_metadata(&target).ok();
        if entry.file_type().is_dir() {
            if existing.as_ref().is_some_and(|m| !m.is_dir()) {
                fs::remove_file(&target)?;
            }
            fs::create_dir_all(&target)?;
        } else if entry.file_type().is_symlink() {
            let link = fs::read_link(entry.path())?;
            if fs::read_link(&target).ok().as_ref() != Some(&link) {
                remove_any(&target)?;
                #[cfg(unix)]
                std::os::unix::fs::symlink(link, &target)?;
                #[cfg(not(unix))]
                anyhow::bail!("symlinked project inputs are not supported on this platform");
            }
        } else {
            let same = existing.as_ref().is_some_and(|m| m.is_file())
                && fs::read(&target).ok().as_deref() == Some(fs::read(entry.path())?.as_slice());
            if !same {
                remove_any(&target)?;
                fs::copy(entry.path(), &target)?;
            }
        }
    }
    // Remove what the project no longer has (a stale directory goes with everything under it).
    let mut stale = Vec::new();
    for entry in WalkDir::new(destination)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| !excluded(destination, entry.path()))
    {
        let entry = entry?;
        let relative = entry.path().strip_prefix(destination)?.to_path_buf();
        if !relative.as_os_str().is_empty() && !keep.contains(&relative) {
            stale.push(entry.path().to_path_buf());
        }
    }
    for path in stale {
        // A stale entry under a stale directory is already gone with it.
        remove_any(&path)?;
    }
    Ok(())
}

/// Remove whatever is at `path` (file, link or directory tree); nothing there is fine.
fn remove_any(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => {
            fs::remove_dir_all(path).with_context(|| format!("removing {}", path.display()))
        }
        Ok(_) => fs::remove_file(path).with_context(|| format!("removing {}", path.display())),
        Err(_) => Ok(()),
    }
}

fn excluded(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|relative| {
        relative.components().any(|part| {
            let part = part.as_os_str();
            part == ".git" || part == "target" || part == ".verus-mutants"
        })
    })
}

pub fn apply(root: &Path, mutant: &Mutant) -> Result<()> {
    let path = root.join(&mutant.file);
    let mut source = fs::read_to_string(&path)
        .with_context(|| format!("reading mutant target {}", path.display()))?;
    if mutant.campaign == Campaign::Manual {
        // Found again as at discovery: by tokens, inside its function if it
        // names one, every expected occurrence.
        let spans = find::spans(
            &source,
            &mutant.original,
            mutant.function.as_deref(),
            mutant.expected_occurrences,
        )
        .map_err(|why| anyhow::anyhow!("manual mutant {} {why}", mutant.id))?;
        let with = find::replacement(&mutant.original, &mutant.replacement);
        return fs::write(&path, find::apply(&source, &spans, with))
            .with_context(|| format!("writing mutant target {}", path.display()));
    }
    if mutant.expected_occurrences > 1 {
        let count = source.matches(&mutant.original).count();
        anyhow::ensure!(
            count == mutant.expected_occurrences,
            "mutant {} expected {} occurrences, found {}",
            mutant.id,
            mutant.expected_occurrences,
            count
        );
        source = source.replace(&mutant.original, &mutant.replacement);
        return fs::write(&path, source)
            .with_context(|| format!("writing mutant target {}", path.display()));
    }
    anyhow::ensure!(
        mutant.end <= source.len(),
        "mutant {} span is outside its source",
        mutant.id
    );
    anyhow::ensure!(
        source[mutant.start..mutant.end] == mutant.original,
        "mutant {} context changed",
        mutant.id
    );
    source.replace_range(mutant.start..mutant.end, &mutant.replacement);
    fs::write(&path, source).with_context(|| format!("writing mutant target {}", path.display()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_copy_has_the_place_of_the_last_one_unless_that_is_in_use() {
        let dir = tempfile::tempdir().unwrap();
        let (root, target) = (dir.path().join("w"), dir.path().join("target"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(root.join("a.rs"), "").unwrap();
        let place = |copy: &super::Copy| copy.source.file_name().unwrap().to_owned();
        let first = super::Copy::of(&root, &target).unwrap();
        let second = super::Copy::of(&root, &target).unwrap();
        assert_eq!(
            (place(&first), place(&second)),
            ("run-0".into(), "run-1".into())
        );
        drop(first);
        // What a killed run left there is no part of the next copy.
        let left = target.join("verus-mutants-sources/run-0");
        std::fs::create_dir(&left).unwrap();
        std::fs::write(left.join("old.rs"), "").unwrap();
        let third = super::Copy::of(&root, &target).unwrap();
        assert_eq!(place(&third), "run-0");
        assert!(!left.join("old.rs").exists() && left.join("a.rs").exists());
        drop((second, third));
        let kept = std::fs::read_dir(target.join("verus-mutants-sources")).unwrap();
        assert_eq!(kept.count(), 0);
    }

    use std::fs;
    use std::time::{Duration, SystemTime};

    /// An unchanged file keeps its modification time; a changed file is rewritten; a file the project dropped is
    /// removed; `target` is left alone.
    #[test]
    fn sync_rewrites_only_what_changed_and_removes_what_is_gone() {
        let project = tempfile::tempdir().unwrap();
        let copy = tempfile::tempdir().unwrap();
        let p = |rel: &str| project.path().join(rel);
        let c = |rel: &str| copy.path().join(rel);
        fs::create_dir_all(p("a/src")).unwrap();
        fs::write(p("a/src/lib.rs"), "fn a() {}").unwrap();
        fs::write(p("a/src/gone.rs"), "fn gone() {}").unwrap();
        fs::write(p("b.rs"), "fn b() {}").unwrap();
        super::sync_project(project.path(), copy.path()).unwrap();
        fs::create_dir_all(c("target")).unwrap();
        fs::write(c("target/keep"), "build output").unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        for f in ["a/src/lib.rs", "b.rs"] {
            fs::File::options()
                .append(true)
                .open(c(f))
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        fs::write(p("b.rs"), "fn b() { changed }").unwrap();
        fs::remove_file(p("a/src/gone.rs")).unwrap();
        super::sync_project(project.path(), copy.path()).unwrap();
        let mtime = |f: &str| fs::metadata(c(f)).unwrap().modified().unwrap();
        assert_eq!(
            mtime("a/src/lib.rs"),
            old,
            "an unchanged file keeps its mtime"
        );
        assert!(mtime("b.rs") > old, "a changed file is rewritten");
        assert_eq!(fs::read_to_string(c("b.rs")).unwrap(), "fn b() { changed }");
        assert!(
            !c("a/src/gone.rs").exists(),
            "a file the project dropped is removed"
        );
        assert!(c("target/keep").exists(), "target is not touched");
    }
}
