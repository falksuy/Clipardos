use std::cmp::Ordering;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomOrd};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use eframe::egui;
use serde::Deserialize;
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_CANCELLED, HANDLE, HWND};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::{
    BCryptCloseAlgorithmProvider, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData,
    BCryptOpenAlgorithmProvider, BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS,
    BCRYPT_SHA256_ALGORITHM,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    CreateMutexW, GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::Shell::{ShellExecuteExW, ShellExecuteW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_ICONWARNING, MB_OK, SW_HIDE, SW_SHOWNORMAL};

const REPO_API: &str = "https://api.github.com/repos/falksuy/Clipardos/releases/latest";
const USER_AGENT: &str = "Clipardos-Updater/1.0";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim().trim_start_matches(['v', 'V']);
        let core = trimmed.split(['-', '+']).next()?.trim();
        if core.is_empty() {
            return None;
        }
        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u32>().ok()?;
        let minor = parts.next().map(|p| p.parse::<u32>()).transpose().ok()?.unwrap_or(0);
        let patch = parts.next().map(|p| p.parse::<u32>()).transpose().ok()?.unwrap_or(0);
        if parts.next().is_some() {
            return None;
        }
        Some(Self { major, minor, patch })
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.patch == 0 {
            write!(f, "v{}.{}", self.major, self.minor)
        } else {
            write!(f, "v{}.{}.{}", self.major, self.minor, self.patch)
        }
    }
}

pub fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Version { major: 1, minor: 0, patch: 0 })
}

#[derive(Clone, Debug)]
pub struct ReleaseInfo {
    pub version: Version,
    pub tag: String,
    pub notes: String,
    pub html_url: String,
    pub download_url: String,
    pub size: u64,
    pub sha256: Option<[u8; 32]>,
}

#[derive(Clone, Debug)]
pub enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Available(ReleaseInfo),
    Downloading(ReleaseInfo),
    Installing(ReleaseInfo),
    Error(String),
}

enum WorkerEvent {
    CheckOk(Option<ReleaseInfo>),
    CheckErr(String),
    DownloadReady(ReleaseInfo, PathBuf),
    DownloadErr(ReleaseInfo, String),
}

pub struct Progress {
    downloaded: AtomicU64,
    total: AtomicU64,
    cancel: AtomicBool,
}

impl Progress {
    fn new(total: u64) -> Self {
        Self {
            downloaded: AtomicU64::new(0),
            total: AtomicU64::new(total),
            cancel: AtomicBool::new(false),
        }
    }
}

pub struct Updater {
    ctx: egui::Context,
    pub state: UpdateState,
    pub dismissed: bool,
    pub last_check: Option<Instant>,
    rx: mpsc::Receiver<WorkerEvent>,
    tx: mpsc::Sender<WorkerEvent>,
    progress: Option<Arc<Progress>>,
}

impl Updater {
    pub fn new(ctx: egui::Context) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            ctx,
            state: UpdateState::Idle,
            dismissed: false,
            last_check: None,
            rx,
            tx,
            progress: None,
        }
    }

    pub fn check_now(&mut self) {
        if matches!(self.state, UpdateState::Checking | UpdateState::Downloading(_) | UpdateState::Installing(_)) {
            return;
        }
        self.dismissed = false;
        self.state = UpdateState::Checking;
        self.last_check = Some(Instant::now());
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        if let Err(err) = std::thread::Builder::new()
            .name("clipardos-update-check".into())
            .spawn(move || {
                let res = fetch_latest_release();
                let msg = match res {
                    Ok(opt) => WorkerEvent::CheckOk(opt),
                    Err(err) => WorkerEvent::CheckErr(err.to_string()),
                };
                let _ = tx.send(msg);
                crate::app::ui::wake(&ctx);
            })
        {
            self.state = UpdateState::Error(err.to_string());
        }
    }

    pub fn start_update(&mut self, info: ReleaseInfo) {
        if matches!(self.state, UpdateState::Downloading(_) | UpdateState::Installing(_)) {
            return;
        }
        self.dismissed = false;
        let progress = Arc::new(Progress::new(info.size));
        self.progress = Some(progress.clone());
        self.state = UpdateState::Downloading(info.clone());
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        if let Err(err) = std::thread::Builder::new()
            .name("clipardos-update-dl".into())
            .spawn(move || {
                let msg = match download_release(&info, &progress, &ctx) {
                    Ok(path) => WorkerEvent::DownloadReady(info, path),
                    Err(err) => WorkerEvent::DownloadErr(info, err.to_string()),
                };
                let _ = tx.send(msg);
                crate::app::ui::wake(&ctx);
            })
        {
            self.progress = None;
            self.state = UpdateState::Error(err.to_string());
        }
    }

    pub fn cancel_download(&mut self) {
        if let Some(p) = &self.progress {
            p.cancel.store(true, AtomOrd::Relaxed);
        }
    }

    pub fn download_progress(&self) -> (u64, u64) {
        match &self.progress {
            Some(p) => (p.downloaded.load(AtomOrd::Relaxed), p.total.load(AtomOrd::Relaxed)),
            None => (0, 0),
        }
    }

    pub fn poll(&mut self) -> bool {
        let mut launch_ready: Option<(ReleaseInfo, PathBuf)> = None;
        while let Ok(event) = self.rx.try_recv() {
            match event {
                WorkerEvent::CheckOk(Some(info)) => {
                    self.state = UpdateState::Available(info);
                }
                WorkerEvent::CheckOk(None) => {
                    self.state = UpdateState::UpToDate;
                }
                WorkerEvent::CheckErr(err) => {
                    self.state = UpdateState::Error(err);
                }
                WorkerEvent::DownloadReady(info, staged) => {
                    self.progress = None;
                    self.state = UpdateState::Installing(info.clone());
                    launch_ready = Some((info, staged));
                }
                WorkerEvent::DownloadErr(info, err) => {
                    self.progress = None;
                    if err == "cancelled" {
                        self.state = UpdateState::Available(info);
                    } else {
                        self.state = UpdateState::Error(err);
                    }
                }
            }
        }
        if let Some((_info, staged)) = launch_ready {
            if let Err(err) = launch_updater(&staged) {
                crate::log::error(&format!("actualizador: {err:#}"));
                self.state = UpdateState::Error(err.to_string());
                return false;
            }
            return true;
        }
        false
    }
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

fn select_release(release: GitHubRelease, current: Version) -> Result<Option<ReleaseInfo>> {
    if release.draft || release.prerelease {
        return Ok(None);
    }
    let remote = Version::parse(&release.tag_name)
        .ok_or_else(|| anyhow!("no se pudo interpretar la versión remota ({})", release.tag_name))?;
    if remote <= current {
        return Ok(None);
    }
    let asset = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("Clipardos.exe"))
        .or_else(|| release.assets.iter().find(|a| a.name.to_ascii_lowercase().ends_with(".exe")))
        .ok_or_else(|| anyhow!("el lanzamiento {} no incluye Clipardos.exe", release.tag_name))?;
    if !allowed_url(&asset.browser_download_url) {
        bail!("la URL de descarga no es segura");
    }
    let sha256 = parse_sha256(asset.digest.as_deref())?;
    let html_url = if release.html_url.starts_with("https://github.com/") {
        release.html_url
    } else {
        format!("https://github.com/falksuy/Clipardos/releases/tag/{}", release.tag_name)
    };
    Ok(Some(ReleaseInfo {
        version: remote,
        tag: release.tag_name,
        notes: release.body.trim().to_string(),
        html_url,
        download_url: asset.browser_download_url.clone(),
        size: asset.size,
        sha256,
    }))
}

fn allowed_url(url: &str) -> bool {
    let rest = match url.strip_prefix("https://") {
        Some(r) => r,
        None => return false,
    };
    let host = rest.split('/').next().unwrap_or("").to_ascii_lowercase();
    host == "github.com"
        || host.ends_with(".githubusercontent.com")
        || host == "githubusercontent.com"
}

fn fetch_latest_release() -> Result<Option<ReleaseInfo>> {
    let (status, bytes) = http_get(REPO_API, "application/vnd.github+json")?;
    if status == 403 || status == 429 {
        bail!("GitHub limitó temporalmente las consultas; probá de nuevo en unos minutos");
    }
    if status == 404 {
        return Ok(None);
    }
    if status != 200 {
        bail!("GitHub devolvió HTTP {status}");
    }
    let release: GitHubRelease = serde_json::from_slice(&bytes).context("respuesta de GitHub inválida")?;
    select_release(release, current_version())
}

fn update_dir() -> PathBuf {
    crate::config::data_root().join("update")
}

fn download_release(info: &ReleaseInfo, progress: &Arc<Progress>, ctx: &egui::Context) -> Result<PathBuf> {
    let _lock = UpdateLock::acquire();
    let dir = update_dir();
    fs::create_dir_all(&dir).context("no se pudo crear la carpeta de actualización")?;
    let safe_tag: String = info
        .tag
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    let part = dir.join(format!("Clipardos-{safe_tag}.part"));
    let staged = dir.join(format!("Clipardos-{safe_tag}.exe"));
    let _ = fs::remove_file(&part);
    let _ = fs::remove_file(&staged);
    let mut file = File::create(&part).context("no se pudo crear el archivo temporal")?;
    let result = http_download(&info.download_url, &mut file, progress, ctx);
    drop(file);
    if let Err(err) = result {
        let _ = fs::remove_file(&part);
        return Err(err);
    }
    if let Err(err) = validate_pe(&part, info.size) {
        let _ = fs::remove_file(&part);
        return Err(err);
    }
    if let Some(expected) = info.sha256 {
        let actual = sha256_file(&part)?;
        if actual != expected {
            let _ = fs::remove_file(&part);
            bail!("la verificación SHA-256 del ejecutable descargado no coincide");
        }
    }
    fs::rename(&part, &staged).or_else(|_| {
        fs::copy(&part, &staged)?;
        let _ = fs::remove_file(&part);
        Ok::<(), std::io::Error>(())
    })?;
    Ok(staged)
}

struct UpdateLock(HANDLE);

impl UpdateLock {
    fn acquire() -> Option<Self> {
        let handle = unsafe { CreateMutexW(None, true, w!("Local\\Clipardos.UpdateActive")).ok()? };
        Some(Self(handle))
    }

    fn is_busy() -> bool {
        unsafe {
            let Ok(handle) = CreateMutexW(None, false, w!("Local\\Clipardos.UpdateActive")) else {
                return false;
            };
            let busy = GetLastError() == ERROR_ALREADY_EXISTS;
            let _ = CloseHandle(handle);
            busy
        }
    }
}

impl Drop for UpdateLock {
    fn drop(&mut self) {
        unsafe { let _ = CloseHandle(self.0); }
    }
}

struct AlgGuard(BCRYPT_ALG_HANDLE);

impl Drop for AlgGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe { let _ = BCryptCloseAlgorithmProvider(self.0, 0); }
        }
    }
}

struct HashGuard(BCRYPT_HASH_HANDLE);

impl Drop for HashGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe { let _ = BCryptDestroyHash(self.0); }
        }
    }
}

fn parse_sha256(raw: Option<&str>) -> Result<Option<[u8; 32]>> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let Some(hex) = raw.strip_prefix("sha256:") else {
        return Ok(None);
    };
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("digest SHA-256 inválido");
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)?;
    }
    Ok(Some(out))
}

fn sha256_file(path: &Path) -> Result<[u8; 32]> {
    let mut file = File::open(path)?;
    unsafe {
        let mut alg = BCRYPT_ALG_HANDLE::default();
        BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_SHA256_ALGORITHM, PCWSTR::null(), BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0))
            .ok()
            .context("no se pudo iniciar SHA-256")?;
        let alg = AlgGuard(alg);
        let mut hash = BCRYPT_HASH_HANDLE::default();
        BCryptCreateHash(alg.0, &mut hash, None, None, 0)
            .ok()
            .context("no se pudo crear el hash SHA-256")?;
        let hash = HashGuard(hash);
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            BCryptHashData(hash.0, &buf[..n], 0)
                .ok()
                .context("no se pudo calcular el hash SHA-256")?;
        }
        let mut out = [0u8; 32];
        BCryptFinishHash(hash.0, &mut out, 0)
            .ok()
            .context("no se pudo finalizar el hash SHA-256")?;
        Ok(out)
    }
}

fn validate_pe(path: &Path, expected_size: u64) -> Result<()> {
    let meta = fs::metadata(path)?;
    if meta.len() < 256 * 1024 {
        bail!("el archivo descargado está incompleto ({} bytes)", meta.len());
    }
    if expected_size > 0 && meta.len() != expected_size {
        bail!("el tamaño descargado ({}) no coincide con el esperado ({expected_size})", meta.len());
    }
    let mut f = File::open(path)?;
    let mut dos = [0u8; 64];
    f.read_exact(&mut dos)?;
    if &dos[0..2] != b"MZ" {
        bail!("el archivo descargado no es un ejecutable válido");
    }
    let pe_offset = u32::from_le_bytes([dos[60], dos[61], dos[62], dos[63]]) as u64;
    if pe_offset < 64 || pe_offset + 4 > meta.len() {
        bail!("encabezado PE inválido");
    }
    f.seek(SeekFrom::Start(pe_offset))?;
    let mut sig = [0u8; 4];
    f.read_exact(&mut sig)?;
    if &sig != b"PE\0\0" {
        bail!("firma de ejecutable inválida");
    }
    Ok(())
}

struct WinHttpHandle(*mut core::ffi::c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { let _ = WinHttpCloseHandle(self.0); }
        }
    }
}

struct ParsedUrl {
    host: String,
    port: u16,
    path: String,
    https: bool,
}

fn crack_url(url: &str) -> Result<ParsedUrl> {
    let wide: Vec<u16> = url.encode_utf16().collect();
    let mut host = vec![0u16; 256];
    let mut path = vec![0u16; 2048];
    let mut extra = vec![0u16; 2048];
    let mut comp = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: PWSTR(host.as_mut_ptr()),
        dwHostNameLength: host.len() as u32,
        lpszUrlPath: PWSTR(path.as_mut_ptr()),
        dwUrlPathLength: path.len() as u32,
        lpszExtraInfo: PWSTR(extra.as_mut_ptr()),
        dwExtraInfoLength: extra.len() as u32,
        ..Default::default()
    };
    unsafe { WinHttpCrackUrl(&wide, 0, &mut comp) }.context("URL inválida")?;
    let host_str = String::from_utf16_lossy(&host[..comp.dwHostNameLength as usize]);
    let mut full_path = String::from_utf16_lossy(&path[..comp.dwUrlPathLength as usize]);
    if full_path.is_empty() {
        full_path.push('/');
    }
    if comp.dwExtraInfoLength > 0 {
        full_path.push_str(&String::from_utf16_lossy(&extra[..comp.dwExtraInfoLength as usize]));
    }
    Ok(ParsedUrl {
        host: host_str,
        port: comp.nPort,
        path: full_path,
        https: comp.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS,
    })
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn open_request(url: &str, accept: &str) -> Result<(WinHttpHandle, WinHttpHandle, WinHttpHandle)> {
    let parsed = crack_url(url)?;
    if !parsed.https {
        bail!("solo se permiten conexiones HTTPS");
    }
    let agent = to_wide(USER_AGENT);
    let session = unsafe {
        let h = WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0);
        if h.is_null() {
            WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, PCWSTR::null(), PCWSTR::null(), 0)
        } else {
            h
        }
    };
    if session.is_null() {
        return Err(anyhow!("no se pudo iniciar WinHTTP"));
    }
    let session = WinHttpHandle(session);
    unsafe {
        let _ = WinHttpSetTimeouts(session.0, 5_000, 10_000, 15_000, 45_000);
    }
    let host_w = to_wide(&parsed.host);
    let conn = unsafe { WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), parsed.port, 0) };
    if conn.is_null() {
        return Err(anyhow!("no se pudo conectar a {}", parsed.host));
    }
    let conn = WinHttpHandle(conn);
    let verb = to_wide("GET");
    let obj = to_wide(&parsed.path);
    let req = unsafe {
        WinHttpOpenRequest(
            conn.0,
            PCWSTR(verb.as_ptr()),
            PCWSTR(obj.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE | WINHTTP_FLAG_REFRESH,
        )
    };
    if req.is_null() {
        return Err(anyhow!("no se pudo preparar la consulta HTTP"));
    }
    let req = WinHttpHandle(req);
    unsafe {
        let policy = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP.to_ne_bytes();
        let _ = WinHttpSetOption(Some(req.0), WINHTTP_OPTION_REDIRECT_POLICY, Some(&policy));
        let headers: Vec<u16> = format!("Accept: {accept}\r\nUser-Agent: {USER_AGENT}\r\n").encode_utf16().collect();
        WinHttpAddRequestHeaders(req.0, &headers, WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE)
            .context("no se pudieron agregar las cabeceras HTTP")?;
        WinHttpSendRequest(req.0, None, None, 0, 0, 0).context("no se pudo conectar con GitHub")?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).context("sin respuesta de GitHub")?;
    }
    Ok((session, conn, req))
}

fn query_u32_header(req: *mut core::ffi::c_void, level: u32) -> Option<u32> {
    let mut val = 0u32;
    let mut len = std::mem::size_of::<u32>() as u32;
    let mut idx = 0u32;
    unsafe {
        WinHttpQueryHeaders(
            req,
            level | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut val as *mut u32 as *mut core::ffi::c_void),
            &mut len,
            &mut idx,
        )
        .ok()
        .map(|_| val)
    }
}

fn http_get(url: &str, accept: &str) -> Result<(u32, Vec<u8>)> {
    let (_session, _conn, req) = open_request(url, accept)?;
    let status = query_u32_header(req.0, WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
    let mut out = Vec::new();
    let mut buf = [0u8; 32 * 1024];
    loop {
        let mut avail = 0u32;
        unsafe { WinHttpQueryDataAvailable(req.0, &mut avail)? };
        if avail == 0 {
            break;
        }
        let want = (avail as usize).min(buf.len()) as u32;
        let mut read = 0u32;
        unsafe { WinHttpReadData(req.0, buf.as_mut_ptr() as *mut _, want, &mut read)? };
        if read == 0 {
            break;
        }
        if out.len() + read as usize > 4 * 1024 * 1024 {
            bail!("respuesta demasiado grande");
        }
        out.extend_from_slice(&buf[..read as usize]);
    }
    Ok((status, out))
}

fn http_download(url: &str, out: &mut File, progress: &Arc<Progress>, ctx: &egui::Context) -> Result<()> {
    let (_session, _conn, req) = open_request(url, "application/octet-stream")?;
    let status = query_u32_header(req.0, WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
    if status != 200 {
        bail!("la descarga falló (HTTP {status})");
    }
    if let Some(len) = query_u32_header(req.0, WINHTTP_QUERY_CONTENT_LENGTH) {
        if len > 0 {
            progress.total.store(len as u64, AtomOrd::Relaxed);
        }
    }
    let mut buf = vec![0u8; 64 * 1024];
    let mut total_written = 0u64;
    let mut last_paint = Instant::now();
    loop {
        if progress.cancel.load(AtomOrd::Relaxed) {
            bail!("cancelled");
        }
        let mut avail = 0u32;
        unsafe { WinHttpQueryDataAvailable(req.0, &mut avail)? };
        if avail == 0 {
            break;
        }
        let want = (avail as usize).min(buf.len()) as u32;
        let mut read = 0u32;
        unsafe { WinHttpReadData(req.0, buf.as_mut_ptr() as *mut _, want, &mut read)? };
        if read == 0 {
            break;
        }
        out.write_all(&buf[..read as usize])?;
        total_written += read as u64;
        progress.downloaded.store(total_written, AtomOrd::Relaxed);
        if last_paint.elapsed() >= Duration::from_millis(60) {
            last_paint = Instant::now();
            crate::app::ui::wake(ctx);
        }
    }
    out.flush()?;
    Ok(())
}

fn launch_updater(staged: &Path) -> Result<()> {
    let current = std::env::current_exe().context("no se pudo ubicar Clipardos.exe")?;
    let dir = update_dir();
    fs::create_dir_all(&dir)?;
    let helper = dir.join("updater.exe");
    fs::copy(&current, &helper).context("no se pudo preparar el ayudante de actualización")?;
    std::process::Command::new(&helper)
        .arg("--apply-update")
        .arg(staged)
        .arg(&current)
        .spawn()
        .context("no se pudo iniciar el proceso de actualización")?;
    Ok(())
}

pub fn cleanup_temp() {
    let dir = update_dir();
    let old = std::env::current_exe().ok().map(|exe| exe.with_extension("exe.old"));
    if dir.exists() || old.as_ref().is_some_and(|p| p.exists()) {
        std::thread::spawn(move || {
            for _ in 0..15 {
                let mut pending = false;
                if dir.exists() {
                    if UpdateLock::is_busy() || fs::remove_dir_all(&dir).is_err() {
                        pending = true;
                    }
                }
                if let Some(old_path) = old.as_ref() {
                    if old_path.exists() && fs::remove_file(old_path).is_err() {
                        pending = true;
                    }
                }
                if !pending {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        });
    }
}

pub fn maybe_handle_cli() -> bool {
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--copy-update") {
        if let (Some(staged), Some(target)) = (args.get(pos + 1), args.get(pos + 2)) {
            let ok = replace_with_retry(Path::new(staged), Path::new(target)).is_ok();
            std::process::exit(if ok { 0 } else { 1 });
        }
        std::process::exit(1);
    }
    if let Some(pos) = args.iter().position(|a| a == "--apply-update") {
        if let (Some(staged), Some(target)) = (args.get(pos + 1), args.get(pos + 2)) {
            apply_update_helper(Path::new(staged), Path::new(target));
        }
        return true;
    }
    false
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ApplyResult {
    Replaced,
    Cancelled,
    Failed(String),
}

fn resolve_apply(
    staged: &Path,
    target: &Path,
    replace_outcome: std::io::Result<()>,
    elevate: impl FnOnce(&Path, &Path) -> Result<bool>,
) -> ApplyResult {
    match replace_outcome {
        Ok(()) => ApplyResult::Replaced,
        Err(err) if is_access_denied(&err) => match elevate(staged, target) {
            Ok(true) => ApplyResult::Replaced,
            Ok(false) => ApplyResult::Cancelled,
            Err(elev_err) => ApplyResult::Failed(format!("{elev_err:#}")),
        },
        Err(err) => ApplyResult::Failed(format!("{err:#}")),
    }
}

fn apply_update_with(
    staged: &Path,
    target: &Path,
    elevate: impl FnOnce(&Path, &Path) -> Result<bool>,
) -> ApplyResult {
    resolve_apply(staged, target, replace_target(staged, target), elevate)
}

fn show_notice(message: &str, error: bool) {
    let title = to_wide("Clipardos");
    let body = to_wide(message);
    let flags = MB_OK | if error { MB_ICONERROR } else { MB_ICONWARNING };
    unsafe {
        let _ = MessageBoxW(HWND::default(), PCWSTR(body.as_ptr()), PCWSTR(title.as_ptr()), flags);
    }
}

fn apply_update_helper(staged: &Path, target: &Path) {
    crate::i18n::aplicar(&crate::config::load());
    let lock = UpdateLock::acquire();
    wait_for_target_processes(target, Duration::from_secs(12));
    let outcome = apply_update_with(staged, target, run_elevated_copy);
    drop(lock);
    match outcome {
        ApplyResult::Replaced => {
            let _ = std::process::Command::new(target).spawn();
        }
        ApplyResult::Cancelled => {
            crate::log::warn("actualizador: se canceló la elevación de permisos; no se aplicó la actualización");
            show_notice(
                crate::i18n::t("Actualización cancelada. No se otorgó permiso de administrador, así que se mantiene la versión actual."),
                false,
            );
        }
        ApplyResult::Failed(err) => {
            crate::log::error(&format!("actualizador: no se pudo reemplazar ({err})"));
            show_notice(
                &crate::i18n::tf("No se pudo aplicar la actualización:\n{}\n\nSe mantiene la versión actual.", &[&err]),
                true,
            );
        }
    }
}

fn replace_target(staged: &Path, target: &Path) -> std::io::Result<()> {
    let _ = fs::metadata(staged)?;
    if let Some(parent) = target.parent() {
        let probe = parent.join(format!(".clipardos-write-{}.tmp", std::process::id()));
        OpenOptions::new().write(true).create_new(true).open(&probe)?;
        let _ = fs::remove_file(&probe);
    }
    let old = target.with_extension("exe.old");
    let _ = fs::remove_file(&old);
    let mut renamed_old = false;
    for _ in 0..20 {
        match fs::rename(target, &old) {
            Ok(()) => {
                renamed_old = true;
                break;
            }
            Err(e) if is_access_denied_io(&e) => return Err(e),
            Err(_) if !target.exists() => break,
            Err(_) => std::thread::sleep(Duration::from_millis(150)),
        }
    }
    match fs::copy(staged, target) {
        Ok(_) => {
            if renamed_old {
                let _ = fs::remove_file(&old);
            }
            Ok(())
        }
        Err(err) => {
            if renamed_old {
                let _ = fs::rename(&old, target);
            }
            Err(err)
        }
    }
}

fn replace_with_retry(staged: &Path, target: &Path) -> std::io::Result<()> {
    for attempt in 0..20 {
        match replace_target(staged, target) {
            Ok(()) => return Ok(()),
            Err(err) if attempt < 19 && !is_access_denied_io(&err) => {
                std::thread::sleep(Duration::from_millis(150));
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!()
}

fn is_access_denied(err: &std::io::Error) -> bool {
    is_access_denied_io(err)
}

fn is_access_denied_io(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::PermissionDenied || err.raw_os_error() == Some(5)
}

fn run_elevated_copy(staged: &Path, target: &Path) -> Result<bool> {
    let exe = std::env::current_exe()?;
    let verb = to_wide("runas");
    let file = wide_os(exe.as_os_str());
    let params_str = format!("--copy-update \"{}\" \"{}\"", staged.display(), target.display());
    let params = to_wide(&params_str);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        hwnd: HWND::default(),
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        lpDirectory: PCWSTR::null(),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        if let Err(err) = ShellExecuteExW(&mut info) {
            let code = GetLastError();
            if code == ERROR_CANCELLED {
                return Ok(false);
            }
            return Err(err.into());
        }
        if info.hProcess.is_invalid() {
            return Ok(false);
        }
        let _ = WaitForSingleObject(info.hProcess, 30_000);
        let mut exit_code = 1u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut exit_code);
        let _ = CloseHandle(info.hProcess);
        Ok(exit_code == 0)
    }
}

fn wide_os(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

fn wait_for_target_processes(target: &Path, max_wait: Duration) {
    let want = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let my_pid = std::process::id();
    let deadline = Instant::now() + max_wait;
    while Instant::now() < deadline {
        let pids = find_pids_for_path(&want, my_pid);
        if pids.is_empty() {
            break;
        }
        for pid in pids {
            unsafe {
                if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                    let left = deadline.saturating_duration_since(Instant::now());
                    let ms = left.as_millis().min(2000) as u32;
                    let _ = WaitForSingleObject(handle, ms);
                    let _ = CloseHandle(handle);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(80));
    }
}

fn find_pids_for_path(target: &Path, exclude_pid: u32) -> Vec<u32> {
    let mut pids = Vec::new();
    let target_lower = target.to_string_lossy().to_ascii_lowercase();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return pids;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let pid = entry.th32ProcessID;
                if pid != 0 && pid != exclude_pid {
                    if let Ok(proc_h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                        let mut buf = [0u16; 1024];
                        let mut len = buf.len() as u32;
                        if QueryFullProcessImageNameW(proc_h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok() {
                            let path_str = String::from_utf16_lossy(&buf[..len as usize]);
                            let canon = fs::canonicalize(&path_str).unwrap_or_else(|_| PathBuf::from(&path_str));
                            if canon.to_string_lossy().to_ascii_lowercase() == target_lower {
                                pids.push(pid);
                            }
                        }
                        let _ = CloseHandle(proc_h);
                    }
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }
    pids
}

pub fn open_release_url(url: &str) {
    if !allowed_url(url) {
        return;
    }
    open_url(url);
}

pub fn open_url(url: &str) {
    let op = to_wide("open");
    let target = to_wide(url);
    unsafe {
        let _ = ShellExecuteW(HWND::default(), PCWSTR(op.as_ptr()), PCWSTR(target.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_release(tag: &str, assets: Vec<GitHubAsset>) -> GitHubRelease {
        GitHubRelease {
            tag_name: tag.into(),
            html_url: format!("https://github.com/falksuy/Clipardos/releases/tag/{tag}"),
            body: "Mejoras".into(),
            draft: false,
            prerelease: false,
            assets,
        }
    }

    #[test]
    fn parses_two_and_three_part_versions() {
        assert_eq!(Version::parse("v1.0"), Version::parse("1.0.0"));
        assert_eq!(Version::parse("V1.1"), Some(Version { major: 1, minor: 1, patch: 0 }));
        assert_eq!(Version::parse("1.2").unwrap().to_string(), "v1.2");
        assert_eq!(Version::parse("1.2.3").unwrap().to_string(), "v1.2.3");
        assert!(Version::parse("v1.1").unwrap() > Version::parse("1.0.0").unwrap());
        assert!(Version::parse("v1.10").unwrap() > Version::parse("v1.9").unwrap());
        assert_eq!(Version::parse(env!("CARGO_PKG_VERSION")), Some(current_version()));
    }

    #[test]
    fn ignores_same_or_older_releases_and_selects_portable_exe() {
        let cur = Version { major: 1, minor: 0, patch: 0 };
        let exe_asset = GitHubAsset {
            name: "Clipardos.exe".into(),
            browser_download_url: "https://github.com/falksuy/Clipardos/releases/download/v1.1/Clipardos.exe".into(),
            size: 5_900_000,
            digest: Some(format!("sha256:{}", "ab".repeat(32))),
        };
        let same = sample_release("v1.0", vec![GitHubAsset {
            name: "Clipardos.exe".into(),
            browser_download_url: "https://github.com/falksuy/Clipardos/releases/download/v1.0/Clipardos.exe".into(),
            size: 5_900_000,
            digest: None,
        }]);
        assert!(select_release(same, cur).unwrap().is_none());

        let newer = sample_release("v1.1", vec![exe_asset]);
        let picked = select_release(newer, cur).unwrap().unwrap();
        assert_eq!(picked.tag, "v1.1");
        assert_eq!(picked.version, Version { major: 1, minor: 1, patch: 0 });
        assert_eq!(picked.sha256, Some([0xAB; 32]));
    }

    #[test]
    fn rejects_untrusted_download_urls() {
        let cur = Version { major: 1, minor: 0, patch: 0 };
        let evil = sample_release("v1.1", vec![GitHubAsset {
            name: "Clipardos.exe".into(),
            browser_download_url: "http://evil.example.com/Clipardos.exe".into(),
            size: 1000,
            digest: None,
        }]);
        assert!(select_release(evil, cur).is_err());
    }

    #[test]
    fn computes_sha256_file_digest() {
        let path = std::env::temp_dir().join(format!("clipardos-sha-test-{}.bin", std::process::id()));
        fs::write(&path, b"abc").unwrap();
        let actual = sha256_file(&path).unwrap();
        let _ = fs::remove_file(&path);
        let expected = parse_sha256(Some("sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"))
            .unwrap()
            .unwrap();
        assert_eq!(actual, expected);
    }

    #[test]
    fn winhttp_accepts_non_nul_slice_headers_and_cracks_https_url() {
        let parsed = crack_url(REPO_API).unwrap();
        assert!(parsed.https);
        assert_eq!(parsed.host, "api.github.com");
        assert_eq!(parsed.path, "/repos/falksuy/Clipardos/releases/latest");
        unsafe {
            let agent = to_wide(USER_AGENT);
            let s = WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_NO_PROXY, PCWSTR::null(), PCWSTR::null(), 0);
            assert!(!s.is_null());
            let s = WinHttpHandle(s);
            let host = to_wide("api.github.com");
            let c = WinHttpConnect(s.0, PCWSTR(host.as_ptr()), 443, 0);
            assert!(!c.is_null());
            let c = WinHttpHandle(c);
            let verb = to_wide("GET");
            let path = to_wide("/releases/latest");
            let r = WinHttpOpenRequest(c.0, PCWSTR(verb.as_ptr()), PCWSTR(path.as_ptr()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE);
            assert!(!r.is_null());
            let r = WinHttpHandle(r);
            let headers: Vec<u16> = format!("Accept: application/vnd.github+json\r\nUser-Agent: {USER_AGENT}\r\n").encode_utf16().collect();
            WinHttpAddRequestHeaders(r.0, &headers, WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE).unwrap();
        }
    }

    #[test]
    fn validates_pe_and_replaces_target_exe() {
        let base = std::env::temp_dir().join(format!("clipardos-upd-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let staged = base.join("staged.exe");
        let target = base.join("Clipardos.exe");
        let mut pe = vec![0u8; 300 * 1024];
        pe[0..2].copy_from_slice(b"MZ");
        pe[60..64].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[2000] = 0xAB;
        fs::write(&staged, &pe).unwrap();
        fs::write(&target, b"OLD_BINARY").unwrap();

        assert!(validate_pe(&staged, pe.len() as u64).is_ok());
        assert!(validate_pe(&target, 0).is_err());

        replace_target(&staged, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), pe);
        assert!(!target.with_extension("exe.old").exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn apply_update_reports_cancelled_and_failed_without_silent_success() {
        let base = std::env::temp_dir().join(format!("clipardos-apply-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let staged = base.join("staged.exe");
        let missing = base.join("missing.exe");
        let target = base.join("Clipardos.exe");
        fs::write(&staged, b"NEW").unwrap();
        fs::write(&target, b"OLD").unwrap();

        assert!(matches!(
            apply_update_with(&missing, &target, |_, _| Ok(false)),
            ApplyResult::Failed(_)
        ));
        assert_eq!(fs::read(&target).unwrap(), b"OLD");

        let denied = || Err(std::io::Error::from_raw_os_error(5));
        assert_eq!(
            resolve_apply(&staged, &target, denied(), |_, _| Ok(false)),
            ApplyResult::Cancelled
        );
        assert_eq!(
            resolve_apply(&staged, &target, denied(), |_, _| Ok(true)),
            ApplyResult::Replaced
        );
        assert!(matches!(
            resolve_apply(&staged, &target, denied(), |_, _| Err(anyhow!("uac err"))),
            ApplyResult::Failed(msg) if msg.contains("uac err")
        ));

        replace_with_retry(&staged, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"NEW");

        let _ = fs::remove_dir_all(&base);
    }
}
