use ring::signature::{ED25519, UnparsedPublicKey};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{self, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const RELEASES: &str = "https://github.com/vromero/zootrope-worker/releases";
const API: &str = "https://api.github.com/repos/vromero/zootrope-worker/releases/latest";
const TARGET: &str = "x86_64-pc-windows-msvc";
const BINARY: &str = "zootrope-worker.exe";
const MAX_BINARY: u64 = 256 * 1024 * 1024;
const STAGE_PREFIX: &str = ".zootrope-update-";

#[derive(Clone)]
pub struct Update {
    pub version: Version,
    manifest: Manifest,
    manifest_bytes: Vec<u8>,
    signature: Vec<u8>,
    binary_url: String,
}

#[derive(Clone, Deserialize)]
struct Manifest {
    version: String,
    target: String,
    filename: String,
    size: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

fn client() -> Result<reqwest::blocking::Client, reqwest::Error> {
    reqwest::blocking::Client::builder()
        .user_agent(concat!("zootrope-worker/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .build()
}

fn verification_key() -> Result<Vec<u8>, String> {
    option_env!("ZOOTROPE_UPDATE_PUBLIC_KEY")
        .and_then(|value| hex::decode(value.trim()).ok())
        .filter(|key| key.len() == 32)
        .ok_or_else(|| "Verified updates are unavailable in this build.".into())
}

fn read_limited(
    client: &reqwest::blocking::Client,
    url: &str,
    limit: u64,
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    client
        .get(url)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|error| error.to_string())?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > limit {
        return Err("Release data exceeds the expected size.".into());
    }
    Ok(bytes)
}

fn upgrade_version(tag: &str, current: &Version) -> Option<Version> {
    let version = Version::parse(tag.strip_prefix("worker-v")?).ok()?;
    (version.pre.is_empty() && version.build.is_empty() && version > *current).then_some(version)
}

fn verified_manifest(
    bytes: &[u8],
    signature: &[u8],
    key: &[u8],
    version: &Version,
) -> Result<Manifest, String> {
    UnparsedPublicKey::new(&ED25519, key)
        .verify(bytes, signature)
        .map_err(|_| "The update signature could not be verified.".to_string())?;
    let manifest: Manifest = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    if manifest.version != version.to_string()
        || manifest.target != TARGET
        || manifest.filename != BINARY
        || manifest.size == 0
        || manifest.size > MAX_BINARY
        || hex::decode(&manifest.sha256).map_or(true, |hash| hash.len() != 32)
    {
        return Err("The update manifest does not match this worker.".into());
    }
    Ok(manifest)
}

pub fn check() -> Result<Option<Update>, String> {
    if !cfg!(all(
        target_os = "windows",
        target_arch = "x86_64",
        target_env = "msvc"
    )) {
        return Err("Verified updates are available for Windows x64 builds.".into());
    }
    let key = verification_key()?;
    let client = client().map_err(|error| error.to_string())?;
    let release: Release = serde_json::from_slice(&read_limited(&client, API, 1024 * 1024)?)
        .map_err(|error| error.to_string())?;
    let Some(version) = upgrade_version(&release.tag_name, &Version::parse(VERSION).unwrap())
    else {
        return Ok(None);
    };
    let asset_url = |name: &str| {
        let expected = format!("{RELEASES}/download/{}/{name}", release.tag_name);
        release
            .assets
            .iter()
            .find(|asset| asset.name == name && asset.browser_download_url == expected)
            .map(|asset| asset.browser_download_url.clone())
            .ok_or_else(|| format!("The release is missing {name}."))
    };
    let bytes = read_limited(&client, &asset_url("worker-update.json")?, 4096)?;
    let signature = read_limited(&client, &asset_url("worker-update.sig")?, 64)?;
    let manifest = verified_manifest(&bytes, &signature, &key, &version)?;
    Ok(Some(Update {
        version,
        manifest,
        manifest_bytes: bytes,
        signature,
        binary_url: asset_url(BINARY)?,
    }))
}

impl Update {
    pub fn release_url(&self) -> String {
        format!("{RELEASES}/tag/worker-v{}", self.version)
    }
}

fn download(update: &Update, destination: &Path) -> Result<(), String> {
    let response = client()
        .and_then(|client| client.get(&update.binary_url).send())
        .and_then(|response| response.error_for_status())
        .map_err(|error| error.to_string())?;
    let mut file = fs::File::create(destination).map_err(|error| error.to_string())?;
    verify_binary(response, &mut file, &update.manifest)?;
    file.sync_all().map_err(|error| error.to_string())
}

fn verify_binary(
    reader: impl Read,
    mut destination: impl Write,
    manifest: &Manifest,
) -> Result<(), String> {
    let mut reader = reader.take(manifest.size + 1);
    let mut hash = Sha256::new();
    let mut size = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = reader
            .read(&mut buffer)
            .map_err(|error| error.to_string())?;
        if count == 0 {
            break;
        }
        size += count as u64;
        hash.update(&buffer[..count]);
        destination
            .write_all(&buffer[..count])
            .map_err(|error| error.to_string())?;
    }
    if size != manifest.size || !hex::encode(hash.finalize()).eq_ignore_ascii_case(&manifest.sha256)
    {
        return Err("The downloaded worker did not pass verification.".into());
    }
    Ok(())
}

// The helper runs from a sibling staging directory so Windows can replace the original.
pub fn prepare_install(update: &Update) -> Result<(), String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let parent = executable
        .parent()
        .ok_or("Cannot find the worker folder.")?;
    let stage = tempfile::Builder::new()
        .prefix(STAGE_PREFIX)
        .tempdir_in(parent)
        .map_err(|error| format!("Could not write to the worker folder: {error}"))?;
    download(update, &stage.path().join("candidate.exe"))?;
    fs::write(
        stage.path().join("worker-update.json"),
        &update.manifest_bytes,
    )
    .map_err(|error| error.to_string())?;
    fs::write(stage.path().join("worker-update.sig"), &update.signature)
        .map_err(|error| error.to_string())?;
    let helper = stage.path().join("helper.exe");
    fs::copy(&executable, &helper).map_err(|error| error.to_string())?;
    let mut child = Command::new(helper)
        .arg("--apply-worker-update")
        .arg(process::id().to_string())
        .arg(&executable)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if stage.path().join("ready").is_file() {
            let _ = stage.keep();
            return Ok(());
        }
        if child
            .try_wait()
            .map_err(|error| error.to_string())?
            .is_some()
        {
            return Err("The update installer could not start.".into());
        }
        thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err("The update installer did not respond.".into())
}

fn replace_and_launch(stage: &Path, executable: &Path) -> io::Result<()> {
    let backup = stage.join("previous.exe");
    fs::rename(executable, &backup)?;
    let result = fs::rename(stage.join("candidate.exe"), executable).and_then(|()| {
        let result = launch_and_wait(stage, executable);
        if result.is_err() {
            fs::rename(executable, stage.join("candidate.exe"))?;
        }
        result
    });
    if let Err(error) = result {
        fs::rename(&backup, executable).map_err(|restore| io::Error::other(
            format!("{error}. Could not restore the previous worker ({restore}). It is available at {}.", backup.display())
        ))?;
        return Err(error);
    }
    Ok(())
}

fn launch_and_wait(stage: &Path, executable: &Path) -> io::Result<()> {
    let mut child = Command::new(executable)
        .arg("--finish-worker-update")
        .arg(stage)
        .spawn()?;
    let launched = stage.join("launched");
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(30) {
        if child.try_wait()?.is_some() {
            return Err(io::Error::other(
                "The updated worker closed during startup.",
            ));
        }
        if launched.is_file() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    child.wait()?;
    Err(io::Error::other(
        "The updated worker did not finish starting.",
    ))
}

fn valid_stage(stage: &Path, executable: &Path) -> bool {
    stage.parent() == executable.parent()
        && stage
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|name| name.starts_with(STAGE_PREFIX))
}

#[cfg(windows)]
fn apply(pid: u32, executable: &Path) -> io::Result<()> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        System::Threading::{OpenProcess, WaitForSingleObject},
    };
    let helper = std::env::current_exe()?;
    let stage = helper
        .parent()
        .filter(|path| valid_stage(path, executable))
        .ok_or_else(|| io::Error::other("Invalid update folder."))?;
    let bytes = fs::read(stage.join("worker-update.json"))?;
    let signature = fs::read(stage.join("worker-update.sig"))?;
    let metadata: Manifest = serde_json::from_slice(&bytes)?;
    let version = upgrade_version(
        &format!("worker-v{}", metadata.version),
        &Version::parse(VERSION).unwrap(),
    )
    .ok_or_else(|| io::Error::other("The staged update version is invalid."))?;
    let key = verification_key().map_err(io::Error::other)?;
    let manifest =
        verified_manifest(&bytes, &signature, &key, &version).map_err(io::Error::other)?;
    verify_binary(
        fs::File::open(stage.join("candidate.exe"))?,
        io::sink(),
        &manifest,
    )
    .map_err(io::Error::other)?;
    let handle = unsafe { OpenProcess(0x0010_0000, 0, pid) }; // SYNCHRONIZE
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let ready = fs::write(stage.join("ready"), b"");
    let exited = ready.is_ok() && unsafe { WaitForSingleObject(handle, 30_000) } == WAIT_OBJECT_0;
    unsafe { CloseHandle(handle) };
    ready?;
    if !exited {
        return Err(io::Error::other("The worker did not close in time."));
    }
    replace_and_launch(stage, executable)
}

pub fn handle_args() -> bool {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match args.first().and_then(|value| value.to_str()) {
        #[cfg(windows)]
        Some("--apply-worker-update") if args.len() == 3 => {
            if let Some(pid) = args[1].to_str().and_then(|value| value.parse().ok()) {
                if let Err(error) = apply(pid, Path::new(&args[2])) {
                    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
                    let text: Vec<u16> = format!("Could not install the worker update. {error}\0")
                        .encode_utf16()
                        .collect();
                    let title: Vec<u16> = "Zootrope Worker\0".encode_utf16().collect();
                    unsafe {
                        MessageBoxW(
                            std::ptr::null_mut(),
                            text.as_ptr(),
                            title.as_ptr(),
                            MB_ICONERROR,
                        )
                    };
                }
            }
            true
        }
        _ => false,
    }
}

pub fn finish_install() {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--finish-worker-update")) {
        return;
    }
    let Some(stage) = args.next().map(PathBuf::from) else {
        return;
    };
    if !std::env::current_exe().is_ok_and(|exe| valid_stage(&stage, &exe))
        || fs::write(stage.join("launched"), b"").is_err()
    {
        return;
    }
    thread::spawn(move || {
        for _ in 0..40 {
            match fs::remove_file(stage.join("helper.exe")) {
                Ok(()) => break,
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                Err(_) => thread::sleep(Duration::from_millis(250)),
            }
        }
        for file in [
            "ready",
            "launched",
            "previous.exe",
            "worker-update.json",
            "worker-update.sig",
        ] {
            let _ = fs::remove_file(stage.join(file));
        }
        let _ = fs::remove_dir(stage);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_only_newer_stable_worker_versions() {
        let current = Version::new(1, 2, 0);
        for tag in [
            "worker-v1.2.0",
            "worker-v1.1.9",
            "worker-v2.0.0-rc.1",
            "v2.0.0",
            "worker-vbad",
        ] {
            assert_eq!(upgrade_version(tag, &current), None);
        }
        assert_eq!(
            upgrade_version("worker-v1.10.0", &current),
            Some(Version::new(1, 10, 0))
        );
    }

    #[test]
    fn validates_signature_and_release_metadata() {
        use ring::{
            rand::SystemRandom,
            signature::{Ed25519KeyPair, KeyPair},
        };
        let random = SystemRandom::new();
        let private = Ed25519KeyPair::generate_pkcs8(&random).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(private.as_ref()).unwrap();
        let version = Version::new(1, 2, 3);
        let bytes = serde_json::to_vec(&serde_json::json!({
            "version": "1.2.3", "target": TARGET, "filename": BINARY, "size": 10, "sha256": "00".repeat(32)
        })).unwrap();
        let signature = pair.sign(&bytes);
        let key = pair.public_key().as_ref();
        assert!(verified_manifest(&bytes, signature.as_ref(), key, &version).is_ok());
        assert!(verified_manifest(&bytes, &[0; 64], key, &version).is_err());
        assert!(
            verified_manifest(&bytes, signature.as_ref(), key, &Version::new(1, 2, 4)).is_err()
        );
    }

    #[test]
    fn missing_candidate_restores_previous_executable() {
        let folder = tempfile::tempdir().unwrap();
        let stage = folder.path().join(".zootrope-update-fixture");
        fs::create_dir(&stage).unwrap();
        let exe = folder.path().join(BINARY);
        fs::write(&exe, b"old executable").unwrap();
        assert!(replace_and_launch(&stage, &exe).is_err());
        assert_eq!(fs::read(exe).unwrap(), b"old executable");
    }

    #[test]
    fn launch_failure_restores_previous_executable() {
        let folder = tempfile::tempdir().unwrap();
        let stage = folder.path().join(".zootrope-update-fixture");
        fs::create_dir(&stage).unwrap();
        let exe = folder.path().join(BINARY);
        fs::write(&exe, b"old executable").unwrap();
        fs::write(stage.join("candidate.exe"), b"invalid executable").unwrap();
        assert!(replace_and_launch(&stage, &exe).is_err());
        assert_eq!(fs::read(exe).unwrap(), b"old executable");
    }

    #[test]
    fn verifies_download_size_and_hash() {
        let binary = b"new executable";
        let manifest = Manifest {
            version: "1.2.3".into(),
            target: TARGET.into(),
            filename: BINARY.into(),
            size: binary.len() as u64,
            sha256: hex::encode(Sha256::digest(binary)),
        };
        assert!(verify_binary(&binary[..], io::sink(), &manifest).is_ok());
        assert!(verify_binary(&binary[..2], io::sink(), &manifest).is_err());
        assert!(verify_binary(&b"bad executable"[..], io::sink(), &manifest).is_err());
    }
}
