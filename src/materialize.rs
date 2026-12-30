use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use walkdir::WalkDir;

use crate::find;
use crate::model::{Campaign, Mutant};

/// **A private copy of the project for controls that edit its source.** Every file keeps its modification time, and the
/// commands build into the project's own target directory. Cargo names a workspace's packages by their paths inside the
/// workspace, but `cargo verus` names them to its driver by the hash of their full path, and Cargo since 1.100 builds a
/// package again when that name changes. So the copy lies at one path (`verus-mutants-sources/copy`), run after run, and all
/// that is built for planted controls is built in it: the next run finds each package that no control changes as built
/// before. A second run on the same target directory at the same time takes a path of its own, and builds anew there.
/// Nothing is written into the project's own tree. The copy goes when it is dropped; what a killed run left goes with the
/// next one.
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
        for entry in fs::read_dir(&base)? {
            let path = entry?.path();
            let left = path.extension().is_some_and(|e| e == "lock")
                && fs::File::open(&path).is_ok_and(|lock| lock.try_lock().is_ok());
            if left {
                remove_any(&path.with_extension(""))?;
                remove_any(&path)?;
            }
        }
        let fixed = base.join("copy");
        let (own, lock) = match hold(&fixed.with_extension("lock"))? {
            Some(lock) => {
                // A run that was killed before it had written its lock's name, or by hand.
                remove_any(&fixed)?;
                fs::create_dir(&fixed).with_context(|| format!("creating {}", fixed.display()))?;
                (fixed, lock)
            }
            None => {
                let own = tempfile::Builder::new()
                    .prefix("run-")
                    .tempdir_in(&base)?
                    .keep();
                let lock = own.with_extension("lock");
                let lock = fs::File::create(&lock)
                    .with_context(|| format!("creating {}", lock.display()))?;
                lock.lock()?;
                (own, lock)
            }
        };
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
        let files = copy_with_times(root, &copy.source, kept)?;
        eprintln!(
            "private copy: {files} files in {:.1} s",
            started.elapsed().as_secs_f64()
        );
        Ok(copy)
    }

    /// Gives every file of the copy a new time, now and each time that one is put back. So nothing that an earlier build left counts as built, by this run or by one before it that
    /// was perhaps killed: with a compiler that cargo is told of by variables alone (`cargo verus`), it knows a build of planted text from one of the clean text by times and by nothing else.
    pub fn renew(&mut self) -> Result<()> {
        self.renewed = true;
        let now = std::time::SystemTime::now();
        for entry in WalkDir::new(&self.source) {
            let entry = entry?;
            if entry.file_type().is_file() {
                set_time(entry.path(), now)?;
            }
        }
        Ok(())
    }

    /// Where the copy lies.
    pub fn path(&self) -> &Path {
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

/// **A target directory of its own for one control that changes a package its own package depends on**, inside the copy. The
/// build of that package holds the planted text, and so does each one between the two: in the project's target directory
/// Cargo would later take them for clean builds, since a file that is put back is as old as before. This one goes with the
/// control. It starts with the clean builds of `cargo verus focus`, which were made of this copy at this path, so Cargo
/// builds what holds the planted text and nothing else.
pub struct Apart(PathBuf);

/// The folder of a target directory that `cargo verus focus` builds in.
const FOCUS: &str = "verus-partial";

impl Apart {
    pub fn of(copy: &Path, target: &Path) -> Result<Apart> {
        let apart = Apart(copy.join("target"));
        remove_any(&apart.0)?;
        fs::create_dir_all(&apart.0).with_context(|| format!("creating {}", apart.0.display()))?;
        let clean = target.join(FOCUS);
        if !clean.is_dir() {
            return Ok(apart);
        }
        let started = std::time::Instant::now();
        // Cargo holds these while it builds: no build is copied half.
        let mut held = Vec::new();
        for entry in WalkDir::new(&clean).max_depth(2) {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy();
            if entry.file_type().is_file() && name.starts_with(".cargo-") && name.ends_with("lock")
            {
                let lock = fs::File::open(entry.path())?;
                lock.lock_shared()?;
                held.push(lock);
            }
        }
        let own = apart.0.join(FOCUS);
        let files = copy_with_times(&clean, &own, |entry| {
            entry.file_name() != "incremental" || !entry.file_type().is_dir()
        })?;
        eprintln!(
            "planted   clean builds copied: {files} files in {:.1} s",
            started.elapsed().as_secs_f64()
        );
        Ok(apart)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Apart {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Copies what `kept` lets through of the tree at `from` to `to`, each file with its modification time. How many files.
fn copy_with_times(
    from: &Path,
    to: &Path,
    kept: impl Fn(&walkdir::DirEntry) -> bool,
) -> Result<usize> {
    let mut files = Vec::new();
    for entry in WalkDir::new(from).into_iter().filter_entry(kept) {
        let entry = entry?;
        let own = to.join(entry.path().strip_prefix(from)?);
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
    Ok(files.len())
}

/// The lock at `path`, or `None` while another run holds it. A run that ends removes its lock, so one that was got on a file
/// that is no longer at `path` holds nothing, and the file that is there now is asked.
fn hold(path: &Path) -> Result<Option<fs::File>> {
    let locking = || format!("locking {}", path.display());
    loop {
        let file = fs::File::options()
            .create(true)
            .append(true)
            .open(path)
            .with_context(locking)?;
        match file.try_lock() {
            Ok(()) if same_file(&file, path) => return Ok(Some(file)),
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Ok(None),
            Err(fs::TryLockError::Error(error)) => return Err(error).with_context(locking),
        }
    }
}

#[cfg(unix)]
fn same_file(file: &fs::File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let there = fs::metadata(path).map(|m| (m.dev(), m.ino()));
    file.metadata().map(|m| (m.dev(), m.ino())).ok() == there.ok()
}

#[cfg(not(unix))]
fn same_file(_: &fs::File, path: &Path) -> bool {
    path.exists()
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
        let _ = fs::remove_file(self.source.with_extension("lock"));
    }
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
    use std::fs;
    use std::time::{Duration, SystemTime};

    /// A copy lies where the last one did, a second one beside it somewhere else, and what a killed run left at the one path is
    /// not taken over: a file that the project no longer has would be built.
    #[test]
    fn a_copy_lies_where_the_last_one_did() {
        let project = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        fs::write(project.path().join("a.rs"), "fn a() {}").unwrap();
        let copy = || super::Copy::of(project.path(), target.path()).unwrap();
        let fixed = target.path().join("verus-mutants-sources/copy");
        let first = copy();
        let beside = copy();
        assert_eq!(first.path(), fixed);
        assert_ne!(beside.path(), fixed);
        drop(first);
        assert!(!fixed.exists());
        fs::create_dir_all(&fixed).unwrap();
        fs::write(fixed.join("left.rs"), "fn left() {}").unwrap();
        let next = copy();
        assert_eq!(next.path(), fixed);
        assert!(fixed.join("a.rs").exists() && !fixed.join("left.rs").exists());
    }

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
