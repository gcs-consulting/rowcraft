//! Downloading and installing an update.
//!
//! The release's installer is downloaded to a fresh temporary folder and its
//! SHA-256 is checked against the digest GitHub publishes for the asset. Then:
//!
//! * macOS: the disk image is mounted, the new `Rowcraft.app` is copied next to
//!   the running one (same volume, so the swap is a rename), and its signature,
//!   bundle id and version are checked. When Rowcraft quits, a small shell
//!   helper waits for it to exit, swaps the bundles and (on restart) opens the
//!   new one.
//! * Windows: the NSIS setup is run silently (`/S /UPDATE`) when Rowcraft
//!   quits; it waits until `rowcraft.exe` can be replaced and, with
//!   `/RELAUNCH`, starts the new version.
//!
//! Elsewhere, or when Rowcraft isn't running from an installed copy, the
//! caller falls back to opening the download in the browser.

use crate::update::{Release, REPO};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Staged {
    pub version: String,
    /// The new app bundle (macOS) or the setup program (Windows).
    payload: PathBuf,
    /// The bundle being replaced (macOS).
    #[allow(dead_code)]
    target: Option<PathBuf>,
    /// Temporary folder to remove afterwards.
    work: PathBuf,
}

#[derive(Clone, Debug)]
pub enum Stage {
    Downloading { done: u64, total: u64 },
    Preparing,
    Ready(Staged),
    Failed(String),
    Cancelled,
}

pub struct Job {
    pub stage: Arc<Mutex<Stage>>,
    cancel: Arc<AtomicBool>,
}

impl Job {
    pub fn stage(&self) -> Stage {
        self.stage.lock().map(|s| s.clone()).unwrap_or(Stage::Failed("The update stopped unexpectedly".into()))
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// Why this copy of Rowcraft can't update itself, if it can't.
pub fn unsupported_reason() -> Option<String> {
    if cfg!(target_os = "macos") {
        match current_bundle() {
            Ok(_) => None,
            Err(e) => Some(e),
        }
    } else if cfg!(target_os = "windows") {
        None
    } else {
        Some("Automatic installs are available on macOS and Windows".into())
    }
}

/// The running `.app` bundle, when Rowcraft runs from one it may replace.
fn current_bundle() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Couldn't find the running app: {e}"))?;
    let exe = exe.canonicalize().unwrap_or(exe);
    let bundle = exe
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .filter(|b| b.extension().is_some_and(|e| e == "app"))
        .ok_or("Rowcraft isn't running from an installed app")?;
    let s = bundle.to_string_lossy();
    if s.contains("/AppTranslocation/") || s.starts_with("/Volumes/") {
        return Err("Move Rowcraft to the Applications folder to install updates".into());
    }
    Ok(bundle.to_path_buf())
}

/// Start downloading and preparing the update in the background.
pub fn start(release: Release, wake: impl Fn() + Send + Sync + 'static) -> Job {
    let stage = Arc::new(Mutex::new(Stage::Downloading { done: 0, total: 0 }));
    let cancel = Arc::new(AtomicBool::new(false));
    let job = Job { stage: stage.clone(), cancel: cancel.clone() };
    std::thread::spawn(move || {
        let set = |s: Stage| {
            if let Ok(mut g) = stage.lock() {
                *g = s;
            }
            wake();
        };
        let result = prepare(&release, &cancel, &|done, total| set(Stage::Downloading { done, total }), &|| set(Stage::Preparing));
        set(match result {
            Ok(s) => Stage::Ready(s),
            Err(_) if cancel.load(Ordering::SeqCst) => Stage::Cancelled,
            Err(e) => Stage::Failed(e),
        });
    });
    job
}

fn prepare(release: &Release, cancel: &AtomicBool, progress: &dyn Fn(u64, u64), preparing: &dyn Fn()) -> Result<Staged, String> {
    let target = if cfg!(target_os = "macos") { Some(current_bundle()?) } else { None };
    prepare_for(release, target, cancel, progress, preparing)
}

fn prepare_for(release: &Release, target: Option<PathBuf>, cancel: &AtomicBool, progress: &dyn Fn(u64, u64), preparing: &dyn Fn()) -> Result<Staged, String> {
    let url = release.download.as_deref().ok_or("This release has no installer for this computer")?;
    let prefix = format!("https://github.com/{REPO}/releases/download/");
    if !url.starts_with(&prefix) {
        return Err("The installer isn't hosted in Rowcraft's GitHub releases".into());
    }
    let digest = release.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")).ok_or("GitHub published no checksum for the installer")?.to_lowercase();
    let work = std::env::temp_dir().join(format!("rowcraft-update-{}", release.version));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| format!("Couldn't create {}: {e}", work.display()))?;
    let file = work.join(if cfg!(target_os = "windows") { "Rowcraft-Setup.exe" } else { "Rowcraft.dmg" });

    let result = (|| {
        download(url, &file, &digest, cancel, progress)?;
        preparing();
        let payload = if cfg!(target_os = "macos") { stage_mac(&file, &work, target.as_deref().unwrap(), &release.version)? } else { file.clone() };
        Ok(Staged { version: release.version.clone(), payload, target: target.clone(), work: work.clone() })
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&work);
    }
    result
}

fn download(url: &str, to: &Path, digest: &str, cancel: &AtomicBool, progress: &dyn Fn(u64, u64)) -> Result<(), String> {
    let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(15)).timeout_read(Duration::from_secs(60)).build();
    let resp = agent.get(url).set("User-Agent", &format!("Rowcraft/{}", crate::update::CURRENT)).call().map_err(|e| format!("Couldn't download the update: {e}"))?;
    let total: u64 = resp.header("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut reader = resp.into_reader();
    let mut out = std::fs::File::create(to).map_err(|e| format!("Couldn't save the update: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    let mut last = 0u64;
    progress(0, total);
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("Cancelled".into());
        }
        let n = reader.read(&mut buf).map_err(|e| format!("The download was interrupted: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n]).map_err(|e| format!("Couldn't save the update: {e}"))?;
        done += n as u64;
        if done - last >= 256 * 1024 {
            last = done;
            progress(done, total);
        }
    }
    out.sync_all().map_err(|e| format!("Couldn't save the update: {e}"))?;
    progress(done, total);
    let got: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != digest {
        return Err("The downloaded installer doesn't match GitHub's checksum".into());
    }
    Ok(())
}

fn run(cmd: &mut std::process::Command) -> Result<String, String> {
    let out = cmd.output().map_err(|e| format!("Couldn't run {:?}: {e}", cmd.get_program()))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(format!("{:?} failed: {}", cmd.get_program(), String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Mount the disk image and copy its app next to `target`; returns the copy.
fn stage_mac(dmg: &Path, work: &Path, target: &Path, version: &str) -> Result<PathBuf, String> {
    use std::process::Command;
    let mnt = work.join("mnt");
    std::fs::create_dir_all(&mnt).map_err(|e| e.to_string())?;
    run(Command::new("/usr/bin/hdiutil").args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-quiet", "-mountpoint"]).arg(&mnt).arg(dmg))?;
    let copied = (|| {
        let app = std::fs::read_dir(&mnt)
            .map_err(|e| e.to_string())?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .find(|p| p.extension().is_some_and(|e| e == "app") && !p.is_symlink())
            .ok_or("The disk image holds no app")?;
        let parent = target.parent().ok_or("The app has no folder")?;
        let staged = parent.join(".Rowcraft-update.app");
        if staged.exists() {
            std::fs::remove_dir_all(&staged).map_err(|e| format!("Couldn't clear an earlier update: {e}"))?;
        }
        run(Command::new("/usr/bin/ditto").arg(&app).arg(&staged)).map_err(|_| format!("Couldn't write to {}; install the update by hand", parent.display()))?;
        Ok::<_, String>(staged)
    })();
    let _ = run(Command::new("/usr/bin/hdiutil").args(["detach", "-quiet", "-force"]).arg(&mnt));
    let staged = copied?;
    let check = (|| {
        run(Command::new("/usr/bin/codesign").args(["--verify", "--deep", "--strict"]).arg(&staged)).map_err(|_| "The new app's signature is invalid".to_string())?;
        let plist = staged.join("Contents/Info.plist");
        let key = |k: &str| run(Command::new("/usr/bin/plutil").args(["-extract", k, "raw", "-o", "-"]).arg(&plist));
        if key("CFBundleIdentifier")? != "app.rowcraft.Rowcraft" {
            return Err("The disk image holds a different app".to_string());
        }
        let v = key("CFBundleShortVersionString")?;
        if v != version {
            return Err(format!("The disk image holds version {v}, not {version}"));
        }
        Ok(())
    })();
    if let Err(e) = check {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(e);
    }
    Ok(staged)
}

/// Waits for Rowcraft (pid $1) to exit, swaps the new bundle ($2) in for the
/// old one ($3), restoring the old one if that fails, removes the temporary
/// folder ($4) and opens the app when $5 is 1.
#[cfg(target_os = "macos")]
const MAC_HELPER: &str = r#"
pid=$1; new=$2; target=$3; work=$4; relaunch=$5
i=0
while kill -0 "$pid" 2>/dev/null && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done
old="$target.old-$$"
if mv "$target" "$old"; then
  if mv "$new" "$target"; then rm -rf "$old"; else mv "$old" "$target"; fi
fi
rm -rf "$new" "$work"
if [ "$relaunch" = 1 ]; then open "$target"; fi
"#;

/// Hand the update over to a process that installs it once Rowcraft has exited.
pub fn apply(s: &Staged, relaunch: bool) -> Result<(), String> {
    use std::process::{Command, Stdio};
    #[cfg(target_os = "macos")]
    {
        let target = s.target.as_ref().ok_or("No app to replace")?;
        Command::new("/bin/sh")
            .arg("-c")
            .arg(MAC_HELPER)
            .arg("rowcraft-update")
            .arg(std::process::id().to_string())
            .arg(&s.payload)
            .arg(target)
            .arg(&s.work)
            .arg(if relaunch { "1" } else { "0" })
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Couldn't start the installer: {e}"))?;
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut cmd = Command::new(&s.payload);
        cmd.args(["/S", "/UPDATE"]);
        if relaunch {
            cmd.arg("/RELAUNCH");
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(|e| format!("Couldn't start the installer: {e}"))?;
        Ok(())
    }
}

/// Throw away a prepared update that won't be installed.
pub fn discard(s: &Staged) {
    if s.target.is_some() {
        let _ = std::fs::remove_dir_all(&s.payload);
    }
    let _ = std::fs::remove_dir_all(&s.work);
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// End to end against the live latest release: download, checksum, mount,
    /// stage next to a dummy Rowcraft.app, verify, and swap it in with the helper.
    /// `cargo test -- --ignored live_update`
    #[test]
    #[ignore]
    fn live_update() {
        let release = crate::update::fetch_latest().unwrap().expect("a published release");
        let dir = std::env::temp_dir().join(format!("rowcraft-live-update-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let target = dir.join("Rowcraft.app");
        std::fs::create_dir_all(target.join("Contents")).unwrap();
        std::fs::write(target.join("Contents/old-marker"), "old").unwrap();
        let staged = prepare_for(&release, Some(target.clone()), &AtomicBool::new(false), &|_, _| {}, &|| {}).unwrap();
        assert!(staged.payload.join("Contents/MacOS/rowcraft").exists());
        // Hand over as if Rowcraft were quitting; this test process stands in for it,
        // so run the helper against an exited pid instead.
        let status = std::process::Command::new("/bin/sh")
            .arg("-c").arg(MAC_HELPER).arg("t")
            .args(["999999"]).arg(&staged.payload).arg(&target).arg(&staged.work).arg("0")
            .status().unwrap();
        assert!(status.success());
        let v = run(std::process::Command::new("/usr/bin/plutil").args(["-extract", "CFBundleShortVersionString", "raw", "-o", "-"]).arg(target.join("Contents/Info.plist"))).unwrap();
        assert_eq!(v, release.version);
        assert!(!target.join("Contents/old-marker").exists());
        assert!(!staged.payload.exists() && !staged.work.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
