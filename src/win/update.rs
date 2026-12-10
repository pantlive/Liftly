//! 更新由 Windows 主线程驱动，网络请求和下载在后台执行。

use std::cell::Cell;
use std::ffi::{c_void, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, ERROR_WRITE_PROTECT, HWND, WAIT_OBJECT_0,
};
use windows_sys::Win32::Networking::WinHttp::*;
use windows_sys::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, SYNCHRONIZE,
};
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, OpenProcess, ResumeThread, TerminateProcess, WaitForSingleObject,
    CREATE_SUSPENDED, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Downloads, ILCreateFromPathW, ILFree, SHGetKnownFolderPath,
    SHOpenFolderAndSelectItems, KF_FLAG_CREATE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::{
    now_ms, wide, App, WndOutcome, APP, MENU_OPEN, OVERLAY_PICKER, WM_UPDATE_CHECKED,
    WM_UPDATE_DOWNLOADED,
};
use crate::i18n::{self, Lang, Msg};
use crate::schedule::Phase;
use crate::update::{self, Release};

const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const RELEASE_PATH: &str = "/repos/pantlive/Liftly/releases/latest";
const METADATA_LIMIT: usize = 256 * 1024;
const TIMEOUT_MS: i32 = 15_000;
const DOWNLOAD_DEADLINE: Duration = Duration::from_secs(5 * 60);
pub(super) const TIMER_ID: usize = 3;
pub(super) const POLL_TIMER_ID: usize = 4;
pub(super) const INITIAL_DELAY: u32 = 60_000;
const CHECK_INTERVAL: u32 = 24 * 60 * 60 * 1_000;

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Checking {
        job: Job<Option<Release>>,
        manual: bool,
        previous: Option<Release>,
    },
    Available(Release),
    Downloading {
        job: Job<Download>,
        release: Release,
    },
    Ready {
        file: StagedFile,
        release: Release,
    },
}

#[derive(Clone, Copy)]
enum Prompt {
    Latest,
    Download,
    Restart,
}

#[derive(Default)]
pub(super) struct Updater {
    state: State,
    prompt: Option<Prompt>,
    notified_tag: Option<String>,
    restart: Option<Restart>,
}

impl Updater {
    pub(super) fn take_restart(&mut self) -> Option<Restart> {
        self.restart.take()
    }

    pub(super) fn menu_item(&self, lang: Lang) -> (String, bool) {
        let (msg, tag, busy) = match &self.state {
            State::Available(release) | State::Ready { release, .. } => {
                (Msg::TrayUpdateTo, release.tag.as_str(), false)
            }
            State::Downloading { release, .. } => {
                (Msg::UpdateDownloading, release.tag.as_str(), true)
            }
            State::Checking { .. } => (Msg::TrayCheckUpdate, "", true),
            State::Idle => (Msg::TrayCheckUpdate, "", false),
        };
        (
            i18n::tr(lang, msg).replace("{version}", tag),
            busy || self.prompt.is_some(),
        )
    }

    fn needs_poll(&self) -> bool {
        self.prompt.is_some()
            || matches!(
                self.state,
                State::Checking { .. } | State::Downloading { .. }
            )
    }
}

struct Job<T>(Receiver<io::Result<T>>);

impl<T: Send + 'static> Job<T> {
    fn start(
        hwnd: HWND,
        message: u32,
        work: impl FnOnce() -> io::Result<T> + Send + 'static,
    ) -> Self {
        let (sender, receiver) = mpsc::channel();
        let hwnd = hwnd as usize;
        // 消息只负责唤醒主线程，结果由通道持有，窗口关闭或消息丢失时也能释放。
        let _ = thread::Builder::new().spawn(move || {
            if sender.send(work()).is_ok() {
                unsafe { PostMessageW(hwnd as HWND, message, 0, 0) };
            }
        });
        Self(receiver)
    }

    fn poll(&self) -> Option<io::Result<T>> {
        match self.0.try_recv() {
            Ok(value) => Some(value),
            Err(TryRecvError::Disconnected) => Some(Err(io::Error::other("更新线程已退出"))),
            Err(TryRecvError::Empty) => None,
        }
    }
}

impl App {
    pub(super) fn arm_update_timer(&self, delay: u32) {
        unsafe {
            KillTimer(self.hwnd, TIMER_ID);
            if self.cfg.check_update {
                SetTimer(self.hwnd, TIMER_ID, delay, None);
            }
        }
    }

    pub(super) fn automatic_update(&mut self) {
        self.arm_update_timer(CHECK_INTERVAL);
        if self.cfg.check_update && self.updater.prompt.is_none() && !prompt_open() {
            self.start_update_check(false);
        }
    }

    fn sync_update_poll_timer(&self) {
        // 更新结果和延后显示的对话框使用独立计时器，避免重置休息计时器。
        unsafe {
            if self.updater.needs_poll() {
                SetTimer(self.hwnd, POLL_TIMER_ID, 1_000, None);
            } else {
                KillTimer(self.hwnd, POLL_TIMER_ID);
            }
        }
    }

    pub(super) fn request_update(&mut self) {
        if prompt_open() || self.updater.prompt.is_some() {
            return;
        }
        match &mut self.updater.state {
            State::Available(_) => self.updater.prompt = Some(Prompt::Download),
            State::Ready { .. } => self.updater.prompt = Some(Prompt::Restart),
            State::Checking { manual, .. } => *manual = true,
            State::Downloading { .. } => {}
            State::Idle => return self.start_update_check(true),
        }
        self.sync_update_poll_timer();
    }

    fn start_update_check(&mut self, manual: bool) {
        // 已有待确认下载的版本也可以由定时检查刷新。
        if matches!(self.updater.state, State::Idle | State::Available(_)) {
            let job = Job::start(self.hwnd, WM_UPDATE_CHECKED, check);
            let previous = match std::mem::take(&mut self.updater.state) {
                State::Available(release) => Some(release),
                _ => None,
            };
            self.updater.state = State::Checking {
                job,
                manual,
                previous,
            };
            self.sync_update_poll_timer();
        }
    }

    pub(super) fn handle_update_result(&mut self) -> WndOutcome {
        self.poll_update();
        self.sync_update_poll_timer();
        WndOutcome::ShowUpdate
    }

    fn poll_update(&mut self) {
        let lang = i18n::current();
        match &self.updater.state {
            State::Checking { job, .. } => {
                let Some(result) = job.poll() else { return };
                let State::Checking {
                    manual, previous, ..
                } = std::mem::take(&mut self.updater.state)
                else {
                    unreachable!();
                };
                self.arm_update_timer(CHECK_INTERVAL);
                if !manual && !self.cfg.check_update {
                    if let Some(release) = previous {
                        self.updater.state = State::Available(release);
                    }
                    return;
                }
                match result {
                    Ok(Some(release)) => {
                        if manual {
                            self.updater.prompt = Some(Prompt::Download);
                        } else if self.updater.notified_tag.as_deref() != Some(&release.tag) {
                            let text = i18n::tr(lang, Msg::UpdateAvailable)
                                .replace("{version}", &release.tag);
                            if self
                                .tray
                                .update_balloon(i18n::tr(lang, Msg::AppName), &text)
                            {
                                self.updater.notified_tag = Some(release.tag.clone());
                            }
                        }
                        self.updater.state = State::Available(release);
                    }
                    Ok(None) if manual => self.updater.prompt = Some(Prompt::Latest),
                    Ok(None) => self.updater.notified_tag = None,
                    Err(_) => {
                        if let Some(release) = previous {
                            self.updater.state = State::Available(release);
                        }
                        self.update_notice(Msg::UpdateCheckFailed);
                    }
                }
            }
            State::Downloading { job, .. } => {
                let Some(result) = job.poll() else { return };
                let State::Downloading { release, .. } = std::mem::take(&mut self.updater.state)
                else {
                    unreachable!();
                };
                match result {
                    Ok(Download::Staged(file)) => {
                        self.updater.state = State::Ready { file, release };
                        self.updater.prompt = Some(Prompt::Restart);
                    }
                    Ok(Download::Manual(path)) => self.show_manual_download(path),
                    Err(_) => {
                        self.updater.state = State::Available(release);
                        self.update_notice(Msg::UpdateDownloadFailed);
                    }
                }
            }
            _ => {}
        }
    }

    fn update_prompt_allowed(&self) -> bool {
        let now = now_ms();
        let phase = self.schedule.phase();
        let break_due = phase == Phase::Working && now >= self.schedule.deadline_ms();
        !self.locked
            && phase != Phase::Breaking
            && !break_due
            && !self.schedule.warning_active(now)
            && !MENU_OPEN.load(Ordering::SeqCst)
            && OVERLAY_PICKER.with(Cell::get).is_null()
            && unsafe { IsWindowEnabled(self.hwnd) != 0 }
    }

    fn update_notice(&mut self, msg: Msg) {
        let lang = i18n::current();
        self.tray
            .balloon(i18n::tr(lang, Msg::AppName), i18n::tr(lang, msg));
    }

    fn show_manual_download(&mut self, path: PathBuf) {
        self.update_notice(Msg::UpdateManual);
        // Shell 调用可能等待资源管理器，交给后台线程处理。
        let _ = thread::Builder::new().spawn(move || reveal_in_explorer(&path));
    }

    fn accept_update(&mut self, prompt: Prompt) -> bool {
        match prompt {
            Prompt::Latest => {}
            Prompt::Download => {
                if let State::Available(release) = std::mem::take(&mut self.updater.state) {
                    let worker_release = release.clone();
                    let job = Job::start(self.hwnd, WM_UPDATE_DOWNLOADED, move || {
                        download(&worker_release)
                    });
                    let lang = i18n::current();
                    let text =
                        i18n::tr(lang, Msg::UpdateDownloading).replace("{version}", &release.tag);
                    self.tray.balloon(i18n::tr(lang, Msg::AppName), &text);
                    self.updater.state = State::Downloading { job, release };
                }
            }
            Prompt::Restart => {
                if let State::Ready { file, release } = std::mem::take(&mut self.updater.state) {
                    match file.install_and_restart() {
                        Ok(restart) => {
                            self.updater.restart = Some(restart);
                            return true;
                        }
                        Err(InstallError::Move(error)) if write_protected(&error) => {
                            if let Ok(path) = file.save_manual(&release) {
                                self.show_manual_download(path);
                                return false;
                            }
                            self.update_notice(Msg::UpdateInstallFailed);
                        }
                        Err(InstallError::Rollback) => {
                            let lang = i18n::current();
                            let text = restore_failed_text(lang, &backup_path(&file.exe));
                            self.tray.balloon(i18n::tr(lang, Msg::AppName), &text);
                        }
                        Err(_) => self.update_notice(Msg::UpdateInstallFailed),
                    }
                    self.updater.state = State::Available(release);
                }
            }
        }
        false
    }
}

thread_local! {
    // 记录确认框的关闭按钮和是否被锁屏、预警或休息打断。
    static ACTIVE_PROMPT: Cell<Option<(i32, bool)>> = const { Cell::new(None) };
}

fn prompt_open() -> bool {
    ACTIVE_PROMPT.with(|active| active.get().is_some())
}

pub(super) fn suspend_prompt(owner: HWND) {
    ACTIVE_PROMPT.with(|active| {
        let Some((button, _)) = active.get() else {
            return;
        };
        active.set(Some((button, true)));
        unsafe {
            let popup = GetWindow(owner, GW_ENABLEDPOPUP);
            if !popup.is_null() && popup != owner {
                PostMessageW(popup, WM_COMMAND, button as usize, 0);
            }
        }
    });
}

pub(super) fn show_prompt(hwnd: HWND) {
    if prompt_open() {
        return;
    }
    let lang = i18n::current();
    let prompt = APP.with(|cell| {
        let mut slot = cell.try_borrow_mut().ok()?;
        let app = slot.as_mut()?;
        if !app.update_prompt_allowed() {
            return None;
        }
        let prompt = app.updater.prompt.take()?;
        let (msg, version, flags, cancel) = match (prompt, &app.updater.state) {
            (Prompt::Latest, _) => (Msg::UpdateLatest, CURRENT_VERSION, MB_OK, IDOK),
            (Prompt::Download, State::Available(release)) => (
                Msg::UpdateConfirmDownload,
                release.tag.as_str(),
                MB_YESNO | MB_DEFBUTTON2,
                IDNO,
            ),
            (Prompt::Restart, State::Ready { release, .. }) => (
                Msg::UpdateConfirmRestart,
                release.tag.as_str(),
                MB_YESNO | MB_DEFBUTTON2,
                IDNO,
            ),
            _ => return None,
        };
        let text = i18n::tr(lang, msg).replace("{version}", version);
        Some((prompt, text, flags, cancel))
    });
    let Some((prompt, text, flags, cancel)) = prompt else {
        return;
    };

    // 释放 APP 借用后才进入模态循环，让计时、预警和休息继续处理消息。
    ACTIVE_PROMPT.with(|active| active.set(Some((cancel, false))));
    let result = unsafe {
        MessageBoxW(
            hwnd,
            wide(&text).as_ptr(),
            wide(i18n::tr(lang, Msg::AppName)).as_ptr(),
            flags | MB_ICONINFORMATION | MB_SETFOREGROUND,
        )
    };
    let interrupted =
        ACTIVE_PROMPT.with(|active| active.take().is_some_and(|(_, interrupted)| interrupted));
    if unsafe { IsWindow(hwnd) } == 0 {
        return;
    }
    let restart = APP.with(|cell| {
        let mut slot = cell.borrow_mut();
        let Some(app) = slot.as_mut() else {
            return false;
        };
        if interrupted || (result == IDYES && !app.update_prompt_allowed()) {
            app.updater.prompt = Some(prompt);
        } else if result == IDYES && app.accept_update(prompt) {
            return true;
        }
        app.sync_update_poll_timer();
        false
    });
    if restart {
        // 沿用正常窗口关闭路径，退出前移除托盘和钩子。
        unsafe { SendMessageW(hwnd, WM_CLOSE, 0, 0) };
    }
}

struct HttpHandle(*mut c_void);

impl HttpHandle {
    fn new(handle: *mut c_void) -> io::Result<Self> {
        if handle.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(handle))
        }
    }
}

impl Drop for HttpHandle {
    fn drop(&mut self) {
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn check() -> io::Result<Option<Release>> {
    let bytes = get(
        "api.github.com",
        RELEASE_PATH,
        "Accept: application/vnd.github+json\r\n",
        METADATA_LIMIT,
        Duration::from_millis(TIMEOUT_MS as u64),
    )?;
    let release = std::str::from_utf8(&bytes)
        .ok()
        .and_then(update::parse_latest_release)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "无可用的 GitHub Release"))?;
    Ok(update::is_newer(&release.tag, CURRENT_VERSION).then_some(release))
}

fn get(
    host: &str,
    path: &str,
    headers: &str,
    limit: usize,
    deadline: Duration,
) -> io::Result<Vec<u8>> {
    fn verify(ok: i32) -> io::Result<()> {
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    let started = Instant::now();
    unsafe {
        let session = HttpHandle::new(WinHttpOpen(
            wide("Liftly-Updater").as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ))?;
        verify(WinHttpSetTimeouts(
            session.0, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS,
        ))?;
        let connection = HttpHandle::new(WinHttpConnect(session.0, wide(host).as_ptr(), 443, 0))?;
        let request = HttpHandle::new(WinHttpOpenRequest(
            connection.0,
            wide("GET").as_ptr(),
            wide(path).as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        // WinHTTP 默认跟随 HTTPS 重定向，同时禁止降级到 HTTP。
        verify(WinHttpSendRequest(
            request.0,
            wide(headers).as_ptr(),
            u32::MAX,
            null(),
            0,
            0,
            0,
        ))?;
        verify(WinHttpReceiveResponse(request.0, null_mut()))?;
        let mut status = 0_u32;
        let mut size = size_of::<u32>() as u32;
        verify(WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status as *mut u32).cast(),
            &mut size,
            null_mut(),
        ))?;
        if status != 200 {
            return Err(io::Error::other(format!("GitHub HTTP {status}")));
        }
        let mut result = Vec::new();
        let mut buffer = [0_u8; 16 * 1024];
        loop {
            if started.elapsed() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let mut read = 0;
            let want = buffer.len().min(limit - result.len() + 1);
            verify(WinHttpReadData(
                request.0,
                buffer.as_mut_ptr().cast(),
                want as u32,
                &mut read,
            ))?;
            if read == 0 {
                return Ok(result);
            }
            if read as usize > limit - result.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "GitHub 响应超过允许大小",
                ));
            }
            result.extend_from_slice(&buffer[..read as usize]);
        }
    }
}

#[derive(Debug)]
enum Download {
    Staged(StagedFile),
    Manual(PathBuf),
}

fn download(release: &Release) -> io::Result<Download> {
    let path = release
        .url
        .strip_prefix("https://github.com")
        .ok_or(io::ErrorKind::InvalidData)?;
    let bytes = get(
        "github.com",
        path,
        "Accept: application/octet-stream\r\n",
        release.size,
        // 继续限制单次网络等待，允许慢速连接完成整包下载。
        DOWNLOAD_DEADLINE,
    )?;
    if !release.valid_download(&bytes) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "下载文件校验失败",
        ));
    }
    let exe = std::env::current_exe()?;
    let path = staging_path(&exe);
    match write_new_file(&path, &bytes) {
        Ok(()) => Ok(Download::Staged(StagedFile { exe, path })),
        Err(error) if write_protected(&error) => save_manual(release, &bytes).map(Download::Manual),
        Err(error) => Err(error),
    }
}

fn write_protected(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied
        || error.raw_os_error() == Some(ERROR_WRITE_PROTECT as i32)
}

fn write_new_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    // 文件名若已被占用就直接失败，避免覆盖已有文件。
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    let result = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

fn save_manual(release: &Release, bytes: &[u8]) -> io::Result<PathBuf> {
    let dir = downloads_folder()?;
    for index in 0..100 {
        let name = if index == 0 {
            format!("Liftly-{}.exe", release.tag)
        } else {
            format!("Liftly-{} ({index}).exe", release.tag)
        };
        let path = dir.join(name);
        match write_new_file(&path, bytes) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            result => return result.map(|()| path),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

fn downloads_folder() -> io::Result<PathBuf> {
    let mut path = null_mut();
    unsafe {
        let result = SHGetKnownFolderPath(
            &FOLDERID_Downloads,
            KF_FLAG_CREATE as u32,
            null_mut(),
            &mut path,
        );
        let folder = if result >= 0 && !path.is_null() {
            let len = (0..).find(|&index| *path.add(index) == 0).unwrap();
            Ok(PathBuf::from(OsString::from_wide(
                std::slice::from_raw_parts(path, len),
            )))
        } else {
            Err(io::Error::other("无法读取 Windows 下载文件夹"))
        };
        CoTaskMemFree(path.cast());
        folder
    }
}

fn reveal_in_explorer(path: &Path) {
    unsafe {
        if CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) < 0 {
            return;
        }
        let id = ILCreateFromPathW(path_wide(path).as_ptr());
        if !id.is_null() {
            SHOpenFolderAndSelectItems(id, 0, null(), 0);
            ILFree(id);
        }
        CoUninitialize();
    }
}

#[derive(Debug)]
struct StagedFile {
    exe: PathBuf,
    path: PathBuf,
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

enum InstallError {
    Move(io::Error),
    Launch,
    Rollback,
}

impl StagedFile {
    fn save_manual(&self, release: &Release) -> io::Result<PathBuf> {
        let mut bytes = Vec::new();
        fs::File::open(&self.path)?
            .take((release.size + 1) as u64)
            .read_to_end(&mut bytes)?;
        if !release.valid_download(&bytes) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        save_manual(release, &bytes)
    }

    fn install_and_restart(&self) -> Result<Restart, InstallError> {
        let backup = backup_path(&self.exe);
        move_file(&self.exe, &backup, 0).map_err(InstallError::Move)?;
        if let Err(error) = move_file(&self.path, &self.exe, 0) {
            move_file(&backup, &self.exe, 0).map_err(|_| InstallError::Rollback)?;
            return Err(InstallError::Move(error));
        }
        if let Some(child) = create_suspended(&self.exe) {
            Ok(Restart {
                exe: self.exe.clone(),
                backup,
                child,
            })
        } else {
            move_file(&backup, &self.exe, MOVEFILE_REPLACE_EXISTING)
                .map_err(|_| InstallError::Rollback)?;
            Err(InstallError::Launch)
        }
    }
}

pub(super) struct Restart {
    exe: PathBuf,
    backup: PathBuf,
    child: PROCESS_INFORMATION,
}

impl Restart {
    pub(super) fn resume(self, lang: Lang) -> Result<(), String> {
        // 新进程直到旧实例移除托盘并释放互斥量后才运行，兼容不认识 --wait-pid 的发行版。
        let resumed = unsafe { ResumeThread(self.child.hThread) } != u32::MAX;
        unsafe {
            if !resumed {
                TerminateProcess(self.child.hProcess, 1);
                WaitForSingleObject(self.child.hProcess, 1_000);
            }
            CloseHandle(self.child.hThread);
            CloseHandle(self.child.hProcess);
        }
        if resumed {
            return Ok(());
        }
        if move_file(&self.backup, &self.exe, MOVEFILE_REPLACE_EXISTING).is_err() {
            return Err(restore_failed_text(lang, &self.backup));
        }
        Err(i18n::tr(lang, Msg::UpdateInstallFailed).to_owned())
    }
}

fn restore_failed_text(lang: Lang, backup: &Path) -> String {
    let name = backup
        .file_name()
        .unwrap_or(backup.as_os_str())
        .to_string_lossy();
    i18n::tr(lang, Msg::UpdateRestoreFailed).replace("{file}", &name)
}

fn create_suspended(exe: &Path) -> Option<PROCESS_INFORMATION> {
    let mut line = Vec::new();
    let pid = OsString::from(std::process::id().to_string());
    let args = [exe.as_os_str().to_owned(), OsString::from(WAIT_PID), pid]
        .into_iter()
        .chain(launch_args());
    for arg in args {
        if !line.is_empty() {
            line.push(b' ' as u16);
        }
        crate::update::quote_windows_argument(&mut line, arg.encode_wide());
    }
    line.push(0);
    unsafe {
        let mut startup: STARTUPINFOW = std::mem::zeroed();
        startup.cb = size_of::<STARTUPINFOW>() as u32;
        let mut process = std::mem::zeroed();
        let ok = CreateProcessW(
            path_wide(exe).as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_SUSPENDED,
            null(),
            null(),
            &startup,
            &mut process,
        );
        (ok != 0).then_some(process)
    }
}

fn path_wide(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn move_file(from: &Path, to: &Path, flags: u32) -> io::Result<()> {
    if unsafe { MoveFileExW(path_wide(from).as_ptr(), path_wide(to).as_ptr(), flags) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn staging_path(exe: &Path) -> PathBuf {
    let mut path = exe.as_os_str().to_owned();
    path.push(".new");
    path.into()
}

fn backup_path(exe: &Path) -> PathBuf {
    let mut path = exe.as_os_str().to_owned();
    path.push(".old");
    path.into()
}

const WAIT_PID: &str = "--wait-pid";

pub(super) fn launch_args() -> impl Iterator<Item = OsString> {
    let mut args = std::env::args_os().skip(1).peekable();
    if args.peek().is_some_and(|arg| arg == WAIT_PID) {
        args.next();
        args.next();
    }
    args
}

pub(super) fn wait_for_previous_process() -> bool {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(WAIT_PID.as_ref()) {
        return true;
    }
    let Some(pid) = args
        .next()
        .and_then(|arg| arg.to_str()?.parse::<u32>().ok())
    else {
        return false;
    };
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    unsafe {
        let handle = OpenProcess(SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            // 子进程开始执行前，旧进程也可能已经退出。
            return io::Error::last_os_error().raw_os_error()
                == Some(ERROR_INVALID_PARAMETER as i32);
        }
        let wait = WaitForSingleObject(handle, 10_000);
        CloseHandle(handle);
        wait == WAIT_OBJECT_0
    }
}

pub(super) fn cleanup_staging() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = fs::remove_file(staging_path(&exe));
    }
}

pub(super) fn cleanup_backup() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = fs::remove_file(backup_path(&exe));
    }
}
