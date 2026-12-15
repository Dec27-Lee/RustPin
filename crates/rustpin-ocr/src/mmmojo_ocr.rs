use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LoadLibraryExW, LoadLibraryW, LOAD_WITH_ALTERED_SEARCH_PATH,
};

use rustpin_core::PhysicalRect;

use crate::{OcrError, OcrLine, OcrResult, OcrWord};

const MM_METHOD_PUSH: c_int = 1;

const CB_USER_DATA: c_int = 0;
const CB_READ_PUSH: c_int = 1;
const CB_READ_PULL: c_int = 2;
const CB_READ_SHARED: c_int = 3;
const CB_REMOTE_CONNECT: c_int = 4;
const CB_REMOTE_DISCONNECT: c_int = 5;
const CB_REMOTE_PROCESS_LAUNCHED: c_int = 6;
const CB_REMOTE_PROCESS_LAUNCH_FAILED: c_int = 7;
const CB_REMOTE_MOJO_ERROR: c_int = 8;

const PARAM_HOST_PROCESS: c_int = 0;
const PARAM_EXE_PATH: c_int = 2;

const REQ_V3_OCR_PUSH: u32 = 1;
const REQ_V4_HAND_SHAKE: u32 = 10001;
const REQ_V4_OCR_REQ: u32 = 10010;
const REQ_V4_OCR_RESP: u32 = 10011;

type FnInitializeMMMojo = unsafe extern "C" fn(c_int, *const *const c_char);
type FnCreateMMMojoEnvironment = unsafe extern "C" fn() -> *mut c_void;
type FnSetMMMojoEnvironmentCallbacks = unsafe extern "C" fn(*mut c_void, c_int, ...);
type FnSetMMMojoEnvironmentInitParams = unsafe extern "C" fn(*mut c_void, c_int, ...);
type FnAppendMMSubProcessSwitchNative =
    unsafe extern "C" fn(*mut c_void, *const c_char, *const u16);
type FnStartMMMojoEnvironment = unsafe extern "C" fn(*mut c_void);
type FnStopMMMojoEnvironment = unsafe extern "C" fn(*mut c_void);
type FnRemoveMMMojoEnvironment = unsafe extern "C" fn(*mut c_void);
type FnCreateMMMojoWriteInfo = unsafe extern "C" fn(c_int, c_int, u32) -> *mut c_void;
type FnGetMMMojoWriteInfoRequest = unsafe extern "C" fn(*mut c_void, u32) -> *mut c_void;
type FnSendMMMojoWriteInfo = unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool;
type FnRemoveMMMojoWriteInfo = unsafe extern "C" fn(*mut c_void);
type FnGetMMMojoReadInfoRequest = unsafe extern "C" fn(*const c_void, *mut u32) -> *const c_void;
type FnRemoveMMMojoReadInfo = unsafe extern "C" fn(*const c_void);

#[derive(Clone, Copy)]
struct MojoApi {
    initialize: FnInitializeMMMojo,
    create_env: FnCreateMMMojoEnvironment,
    set_callbacks: FnSetMMMojoEnvironmentCallbacks,
    set_init_params: FnSetMMMojoEnvironmentInitParams,
    append_switch: FnAppendMMSubProcessSwitchNative,
    start_env: FnStartMMMojoEnvironment,
    stop_env: FnStopMMMojoEnvironment,
    remove_env: FnRemoveMMMojoEnvironment,
    create_write_info: FnCreateMMMojoWriteInfo,
    get_write_request: FnGetMMMojoWriteInfoRequest,
    send_write_info: FnSendMMMojoWriteInfo,
    remove_write_info: FnRemoveMMMojoWriteInfo,
    get_read_request: FnGetMMMojoReadInfoRequest,
    remove_read_info: FnRemoveMMMojoReadInfo,
}

unsafe impl Send for MojoApi {}
unsafe impl Sync for MojoApi {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeOcrProtocol {
    V3Exe,
    V4Dll,
}

#[derive(Debug, Clone)]
pub struct NativeLaunchSpec {
    pub protocol: NativeOcrProtocol,
    pub mojo_dll: PathBuf,
    pub host_exe: PathBuf,
    pub runtime_dir: PathBuf,
    pub component_path: PathBuf,
    pub switches: Vec<(String, PathBuf)>,
}

/// 校验本地 OCR 组件与运行库目录是否满足内置直连条件，并解析启动参数。
pub fn resolve_native_launch(ocr_path: &Path, runtime_dir: &Path) -> Option<NativeLaunchSpec> {
    if !ocr_path.is_file() || !runtime_dir.is_dir() {
        return None;
    }

    let effective_runtime = resolve_effective_runtime_dir(runtime_dir)?;
    let mojo_dll = effective_runtime.join(platform_mojo_dll_name());
    if !mojo_dll.is_file() {
        return None;
    }

    let clean_ocr = clean_windows_path(ocr_path);
    let clean_runtime = clean_windows_path(&effective_runtime);
    let ext = clean_ocr
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())?;

    if ext == "dll" {
        let app_dir = clean_ocr.parent()?.to_path_buf();
        let app_name = clean_ocr.file_stem()?.to_str()?.to_string();
        let host_exe = find_v4_host_exe(&clean_runtime)?;
        let switches = vec![
            ("no-sandbox".to_string(), PathBuf::new()),
            ("user-lib-dir".to_string(), clean_runtime.clone()),
            ("type".to_string(), PathBuf::from(app_name)),
            ("app-path".to_string(), app_dir),
        ];
        Some(NativeLaunchSpec {
            protocol: NativeOcrProtocol::V4Dll,
            mojo_dll,
            host_exe,
            runtime_dir: clean_runtime,
            component_path: clean_ocr,
            switches,
        })
    } else if ext == "exe" {
        // 微信 3.9.x 的 WeChatOCR.exe 仅需传递 user-lib-dir，无需 Chromium 4.x 的空值 no-sandbox 开关。
        let switches = vec![("user-lib-dir".to_string(), clean_runtime.clone())];
        Some(NativeLaunchSpec {
            protocol: NativeOcrProtocol::V3Exe,
            mojo_dll,
            host_exe: clean_ocr.clone(),
            runtime_dir: clean_runtime,
            component_path: clean_ocr,
            switches,
        })
    } else {
        None
    }
}

pub(crate) const fn platform_mojo_dll_name() -> &'static str {
    if cfg!(target_pointer_width = "64") {
        "mmmojo_64.dll"
    } else {
        "mmmojo.dll"
    }
}

/// 若用户选择了微信安装根目录（如 `...\Tencent\WeChat`），自动向下探测一级版本目录（如 `[3.9.2.23]`）。
pub(crate) fn resolve_effective_runtime_dir(dir: &Path) -> Option<PathBuf> {
    let mojo_name = platform_mojo_dll_name();
    if dir.join(mojo_name).is_file() {
        return Some(dir.to_path_buf());
    }
    let mut subdirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.join(mojo_name).is_file())
        .collect();
    subdirs.sort_by(|a, b| crate::local_ocr::natural_path_cmp(a, b));
    subdirs.pop()
}

/// 仅匹配微信 4.x 的宿主页程序，禁止将 3.x 的 `WeChat.exe` 误配给 `wxocr.dll` 导致子进程秒退断开。
pub(crate) fn find_v4_host_exe(runtime_dir: &Path) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(parent) = runtime_dir.parent() {
        candidates.push(parent.join("Weixin.exe"));
        candidates.push(parent.join("weixin.exe"));
    }
    candidates.push(runtime_dir.join("Weixin.exe"));
    candidates.push(runtime_dir.join("WeixinExt.exe"));
    candidates.into_iter().find(|p| p.is_file())
}

fn clean_windows_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let trimmed = if stripped.len() > 3 {
        stripped.trim_end_matches(['\\', '/'])
    } else {
        stripped
    };
    PathBuf::from(trimmed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionPhase {
    Pending,
    Ready,
    Failed,
}

struct SessionShared {
    protocol: NativeOcrProtocol,
    api: MojoApi,
    state: Mutex<SessionState>,
    cv: Condvar,
}

const V3_POST_CONNECT_INIT_GRACE: Duration = Duration::from_millis(300);

struct SessionState {
    phase: SessionPhase,
    connected: bool,
    connected_at: Option<Instant>,
    last_error: Option<String>,
    pending_dims: HashMap<u64, (u32, u32)>,
    completed: HashMap<u64, Result<OcrResult, String>>,
}

struct MojoOcrSession {
    key: (PathBuf, PathBuf),
    protocol: NativeOcrProtocol,
    api: MojoApi,
    env: *mut c_void,
    shared: Arc<SessionShared>,
    raw_user_data: *mut c_void,
    /// 保持传入 `SetMMMojoEnvironmentInitParams` / `AppendMMSubProcessSwitchNative` 的缓冲存活至会话结束，
    /// 避免部分版本 `mmmojo_64.dll` 异步拉起子进程时读取到已释放的悬空指针。
    _exe_wide: Vec<u16>,
    _switch_bufs: Vec<(CString, Vec<u16>)>,
    last_used: Instant,
}

// 仅在全局互斥锁保护下访问环境句柄
unsafe impl Send for MojoOcrSession {}

impl Drop for MojoOcrSession {
    fn drop(&mut self) {
        unsafe {
            if !self.env.is_null() {
                (self.api.stop_env)(self.env);
                (self.api.remove_env)(self.env);
                self.env = std::ptr::null_mut();
            }
            if !self.raw_user_data.is_null() {
                let _ = Arc::from_raw(self.raw_user_data as *const SessionShared);
                self.raw_user_data = std::ptr::null_mut();
            }
        }
    }
}

static LOADED_MOJO: OnceLock<Mutex<Option<(PathBuf, MojoApi)>>> = OnceLock::new();
static GLOBAL_SESSION: OnceLock<Mutex<Option<MojoOcrSession>>> = OnceLock::new();
static NEXT_TASK_ID: AtomicU64 = AtomicU64::new(2);

/// 通过内置 MMMojo IPC 直接调用本地 OCR 组件识别指定图片路径。
pub fn recognize_image_native(
    spec: &NativeLaunchSpec,
    image_path: &Path,
    img_width: u32,
    img_height: u32,
) -> Result<OcrResult, OcrError> {
    let api = load_mojo_api(&spec.mojo_dll).map_err(OcrError::Failed)?;
    let session_lock = GLOBAL_SESSION.get_or_init(|| Mutex::new(None));
    let mut guard = session_lock
        .lock()
        .map_err(|_| OcrError::Failed("本地 OCR 会话锁异常".into()))?;

    let key = (spec.component_path.clone(), spec.runtime_dir.clone());
    let abs_path = canonical_windows_path(image_path);

    for attempt in 0..2 {
        let reused = match guard.as_ref() {
            Some(session) if session.key == key => {
                let st = session.shared.state.lock().ok();
                !matches!(st.map(|s| s.phase), Some(SessionPhase::Failed) | None)
            }
            _ => false,
        };

        if !reused {
            *guard = None;
            let session = start_session(api, spec, key.clone())?;
            *guard = Some(session);
        }

        let session = guard
            .as_mut()
            .ok_or_else(|| OcrError::Failed("本地 OCR 会话初始化失败".into()))?;
        session.last_used = Instant::now();

        if let Err(err) = wait_ready(&session.shared, Duration::from_secs(6)) {
            *guard = None;
            if reused && attempt == 0 {
                continue;
            }
            return Err(err);
        }

        let task_id = NEXT_TASK_ID.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut st) = session.shared.state.lock() {
            st.pending_dims.insert(task_id, (img_width, img_height));
        }

        let (request_id, payload) = match session.protocol {
            NativeOcrProtocol::V4Dll => (REQ_V4_OCR_REQ, encode_v4_request(task_id, &abs_path)),
            NativeOcrProtocol::V3Exe => (REQ_V3_OCR_PUSH, encode_v3_request(task_id, &abs_path)),
        };

        if !send_pb(session.api, session.env, request_id, &payload) {
            if let Ok(mut st) = session.shared.state.lock() {
                st.pending_dims.remove(&task_id);
            }
            *guard = None;
            if reused && attempt == 0 {
                continue;
            }
            return Err(OcrError::Failed("发送本地 OCR 识别请求失败".into()));
        }

        match wait_task_result(&session.shared, task_id, Duration::from_secs(12)) {
            Ok(mut ocr) => {
                if let Some(s) = guard.as_mut() {
                    s.last_used = Instant::now();
                }
                normalize_bounds(&mut ocr, img_width, img_height);
                return Ok(ocr);
            }
            Err(err) => {
                if let Ok(mut st) = session.shared.state.lock() {
                    st.pending_dims.remove(&task_id);
                }
                let disconnected = err.contains("超时") || err.contains("断开");
                if disconnected {
                    *guard = None;
                }
                if reused && disconnected && attempt == 0 {
                    continue;
                }
                return Err(OcrError::Failed(err));
            }
        }
    }

    Err(OcrError::Failed("本地 OCR 重试后仍未成功".into()))
}

/// 若本地 OCR 长驻子进程已闲置超过 `max_idle`，主动断开并释放后台内存；返回是否执行了释放。
pub fn shutdown_idle_session(max_idle: Duration) -> bool {
    let Some(session_lock) = GLOBAL_SESSION.get() else {
        return false;
    };
    let Ok(mut guard) = session_lock.try_lock() else {
        return false;
    };
    let expired = guard
        .as_ref()
        .is_some_and(|s| s.last_used.elapsed() >= max_idle);
    if expired {
        *guard = None;
        true
    } else {
        false
    }
}

fn load_mojo_api(mojo_dll: &Path) -> Result<MojoApi, String> {
    let lock = LOADED_MOJO.get_or_init(|| Mutex::new(None));
    let mut guard = lock
        .lock()
        .map_err(|_| "本地 OCR 运行库锁异常".to_string())?;
    if let Some((_, api)) = guard.as_ref() {
        return Ok(*api);
    }

    unsafe {
        let file_name = mojo_dll
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(platform_mojo_dll_name());
        let name_wide = to_wide_null(file_name);
        let full_wide = to_wide_null(&mojo_dll.to_string_lossy());

        let module: HMODULE = match GetModuleHandleW(PCWSTR(name_wide.as_ptr())) {
            Ok(m) if !m.is_invalid() => m,
            // 使用 LOAD_WITH_ALTERED_SEARCH_PATH 优先从微信运行库同目录解析依赖 DLL（如 3.9.x 配套库）。
            _ => LoadLibraryExW(
                PCWSTR(full_wide.as_ptr()),
                None,
                LOAD_WITH_ALTERED_SEARCH_PATH,
            )
            .or_else(|_| LoadLibraryW(PCWSTR(full_wide.as_ptr())))
            .map_err(|e| format!("加载 {} 失败：{e}", mojo_dll.display()))?,
        };

        let api = resolve_api(module)?;
        (api.initialize)(0, std::ptr::null());
        *guard = Some((mojo_dll.to_path_buf(), api));
        Ok(api)
    }
}

unsafe fn resolve_api(module: HMODULE) -> Result<MojoApi, String> {
    macro_rules! load_sym {
        ($name:literal, $ty:ty) => {{
            let cname = CString::new($name).map_err(|e| e.to_string())?;
            let proc = GetProcAddress(module, PCSTR(cname.as_ptr() as *const u8))
                .ok_or_else(|| format!("mmmojo 缺少导出符号：{}", $name))?;
            std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(proc)
        }};
    }

    Ok(MojoApi {
        initialize: load_sym!("InitializeMMMojo", FnInitializeMMMojo),
        create_env: load_sym!("CreateMMMojoEnvironment", FnCreateMMMojoEnvironment),
        set_callbacks: load_sym!(
            "SetMMMojoEnvironmentCallbacks",
            FnSetMMMojoEnvironmentCallbacks
        ),
        set_init_params: load_sym!(
            "SetMMMojoEnvironmentInitParams",
            FnSetMMMojoEnvironmentInitParams
        ),
        append_switch: load_sym!(
            "AppendMMSubProcessSwitchNative",
            FnAppendMMSubProcessSwitchNative
        ),
        start_env: load_sym!("StartMMMojoEnvironment", FnStartMMMojoEnvironment),
        stop_env: load_sym!("StopMMMojoEnvironment", FnStopMMMojoEnvironment),
        remove_env: load_sym!("RemoveMMMojoEnvironment", FnRemoveMMMojoEnvironment),
        create_write_info: load_sym!("CreateMMMojoWriteInfo", FnCreateMMMojoWriteInfo),
        get_write_request: load_sym!("GetMMMojoWriteInfoRequest", FnGetMMMojoWriteInfoRequest),
        send_write_info: load_sym!("SendMMMojoWriteInfo", FnSendMMMojoWriteInfo),
        remove_write_info: load_sym!("RemoveMMMojoWriteInfo", FnRemoveMMMojoWriteInfo),
        get_read_request: load_sym!("GetMMMojoReadInfoRequest", FnGetMMMojoReadInfoRequest),
        remove_read_info: load_sym!("RemoveMMMojoReadInfo", FnRemoveMMMojoReadInfo),
    })
}

fn start_session(
    api: MojoApi,
    spec: &NativeLaunchSpec,
    key: (PathBuf, PathBuf),
) -> Result<MojoOcrSession, OcrError> {
    let env = unsafe { (api.create_env)() };
    if env.is_null() {
        return Err(OcrError::Failed(
            "CreateMMMojoEnvironment 返回空指针".into(),
        ));
    }

    let shared = Arc::new(SessionShared {
        protocol: spec.protocol,
        api,
        state: Mutex::new(SessionState {
            phase: SessionPhase::Pending,
            connected: false,
            connected_at: None,
            last_error: None,
            pending_dims: HashMap::new(),
            completed: HashMap::new(),
        }),
        cv: Condvar::new(),
    });
    let raw_user_data = Arc::into_raw(shared.clone()) as *mut c_void;

    let exe_wide = to_wide_null(&spec.host_exe.to_string_lossy());
    let mut switch_bufs: Vec<(CString, Vec<u16>)> = Vec::with_capacity(spec.switches.len());
    for (k, v) in &spec.switches {
        if let Ok(ck) = CString::new(k.as_str()) {
            let vw = to_wide_null(&v.to_string_lossy());
            switch_bufs.push((ck, vw));
        }
    }

    unsafe {
        (api.set_callbacks)(env, CB_USER_DATA, raw_user_data);
        (api.set_callbacks)(env, CB_READ_PUSH, cb_read_push as *const c_void);
        (api.set_callbacks)(env, CB_READ_PULL, cb_read_noop as *const c_void);
        (api.set_callbacks)(env, CB_READ_SHARED, cb_read_noop as *const c_void);
        (api.set_callbacks)(env, CB_REMOTE_CONNECT, cb_remote_connect as *const c_void);
        (api.set_callbacks)(
            env,
            CB_REMOTE_DISCONNECT,
            cb_remote_disconnect as *const c_void,
        );
        (api.set_callbacks)(
            env,
            CB_REMOTE_PROCESS_LAUNCHED,
            cb_process_launched as *const c_void,
        );
        (api.set_callbacks)(
            env,
            CB_REMOTE_PROCESS_LAUNCH_FAILED,
            cb_launch_failed as *const c_void,
        );
        (api.set_callbacks)(env, CB_REMOTE_MOJO_ERROR, cb_mojo_error as *const c_void);

        (api.set_init_params)(env, PARAM_HOST_PROCESS, 1_i32);
        (api.set_init_params)(env, PARAM_EXE_PATH, exe_wide.as_ptr());

        for (ck, vw) in &switch_bufs {
            (api.append_switch)(env, ck.as_ptr(), vw.as_ptr());
        }

        (api.start_env)(env);
    }

    Ok(MojoOcrSession {
        key,
        protocol: spec.protocol,
        api,
        env,
        shared,
        raw_user_data,
        _exe_wide: exe_wide,
        _switch_bufs: switch_bufs,
        last_used: Instant::now(),
    })
}

fn wait_ready(shared: &SessionShared, timeout: Duration) -> Result<(), OcrError> {
    let deadline = Instant::now() + timeout;
    let mut guard = shared
        .state
        .lock()
        .map_err(|_| OcrError::Failed("状态锁异常".into()))?;

    while guard.phase == SessionPhase::Pending {
        let now = Instant::now();
        // 微信 3.9 部分旧版 WeChatOCR.exe 建立 IPC 后不主动推送 Init 握手包：
        // 若 RemoteConnect(true) 已成功且短暂宽限期内未收到 Init 错误，即视为就绪可直接派发任务。
        if shared.protocol == NativeOcrProtocol::V3Exe && guard.connected {
            if let Some(conn_at) = guard.connected_at {
                if now.saturating_duration_since(conn_at) >= V3_POST_CONNECT_INIT_GRACE {
                    guard.phase = SessionPhase::Ready;
                    break;
                }
            }
        }
        if now >= deadline {
            return Err(OcrError::Failed("等待本地 OCR 子进程握手超时".into()));
        }
        let mut wait_dur = deadline - now;
        if shared.protocol == NativeOcrProtocol::V3Exe && guard.connected {
            if let Some(conn_at) = guard.connected_at {
                let grace_left = V3_POST_CONNECT_INIT_GRACE
                    .saturating_sub(now.saturating_duration_since(conn_at));
                if !grace_left.is_zero() && grace_left < wait_dur {
                    wait_dur = grace_left;
                }
            }
        }
        let (next, _) = shared
            .cv
            .wait_timeout(guard, wait_dur)
            .map_err(|_| OcrError::Failed("等待状态异常".into()))?;
        guard = next;
    }

    match guard.phase {
        SessionPhase::Ready => Ok(()),
        SessionPhase::Failed => Err(OcrError::Failed(
            guard
                .last_error
                .clone()
                .unwrap_or_else(|| "本地 OCR 子进程初始化失败".into()),
        )),
        SessionPhase::Pending => Err(OcrError::Failed("本地 OCR 子进程未就绪".into())),
    }
}

fn wait_task_result(
    shared: &SessionShared,
    task_id: u64,
    timeout: Duration,
) -> Result<OcrResult, String> {
    let deadline = Instant::now() + timeout;
    let mut guard = shared
        .state
        .lock()
        .map_err(|_| "任务状态锁异常".to_string())?;

    loop {
        if let Some(res) = guard.completed.remove(&task_id) {
            return res;
        }
        if guard.phase == SessionPhase::Failed {
            return Err(guard
                .last_error
                .clone()
                .unwrap_or_else(|| "本地 OCR 子进程已断开".into()));
        }
        let now = Instant::now();
        if now >= deadline {
            return Err("本地 OCR 识别超时".into());
        }
        let (next, _) = shared
            .cv
            .wait_timeout(guard, deadline - now)
            .map_err(|_| "等待识别结果异常".to_string())?;
        guard = next;
    }
}

fn send_pb(api: MojoApi, env: *mut c_void, request_id: u32, payload: &[u8]) -> bool {
    let Ok(len) = u32::try_from(payload.len()) else {
        return false;
    };
    if env.is_null() || len == 0 {
        return false;
    }
    unsafe {
        let write_info = (api.create_write_info)(MM_METHOD_PUSH, 0, request_id);
        if write_info.is_null() {
            return false;
        }
        let buf = (api.get_write_request)(write_info, len);
        if buf.is_null() {
            (api.remove_write_info)(write_info);
            return false;
        }
        std::ptr::copy_nonoverlapping(payload.as_ptr(), buf as *mut u8, payload.len());
        (api.send_write_info)(env, write_info)
    }
}

unsafe extern "C" fn cb_read_push(
    request_id: u32,
    request_info: *const c_void,
    user_data: *mut c_void,
) {
    if user_data.is_null() || request_info.is_null() {
        return;
    }
    let shared = &*(user_data as *const SessionShared);
    let mut size: u32 = 0;
    let ptr = (shared.api.get_read_request)(request_info, &mut size);
    let bytes = if !ptr.is_null() && size > 0 {
        std::slice::from_raw_parts(ptr as *const u8, size as usize)
    } else {
        &[]
    };
    handle_push_message(shared, request_id, bytes);
    (shared.api.remove_read_info)(request_info);
}

unsafe extern "C" fn cb_read_noop(
    _request_id: u32,
    request_info: *const c_void,
    user_data: *mut c_void,
) {
    if !user_data.is_null() && !request_info.is_null() {
        let shared = &*(user_data as *const SessionShared);
        (shared.api.remove_read_info)(request_info);
    }
}

unsafe extern "C" fn cb_remote_connect(is_connected: u8, user_data: *mut c_void) {
    if user_data.is_null() {
        return;
    }
    let shared = &*(user_data as *const SessionShared);
    if let Ok(mut st) = shared.state.lock() {
        if is_connected != 0 {
            st.connected = true;
            st.connected_at.get_or_insert_with(Instant::now);
        } else {
            st.phase = SessionPhase::Failed;
            if st.last_error.is_none() {
                st.last_error = Some("本地 OCR IPC 通道连接失败".into());
            }
        }
        shared.cv.notify_all();
    }
}

unsafe extern "C" fn cb_remote_disconnect(user_data: *mut c_void) {
    if user_data.is_null() {
        return;
    }
    let shared = &*(user_data as *const SessionShared);
    if let Ok(mut st) = shared.state.lock() {
        st.phase = SessionPhase::Failed;
        if st.last_error.is_none() {
            st.last_error = Some("本地 OCR 子进程连接已断开".into());
        }
        shared.cv.notify_all();
    }
}

unsafe extern "C" fn cb_process_launched(_user_data: *mut c_void) {}

unsafe extern "C" fn cb_launch_failed(error_code: c_int, user_data: *mut c_void) {
    if user_data.is_null() {
        return;
    }
    let shared = &*(user_data as *const SessionShared);
    if let Ok(mut st) = shared.state.lock() {
        st.phase = SessionPhase::Failed;
        st.last_error = Some(format!("本地 OCR 子进程启动失败（错误码 {error_code}）"));
        shared.cv.notify_all();
    }
}

unsafe extern "C" fn cb_mojo_error(
    error_buf: *const c_void,
    error_size: c_int,
    user_data: *mut c_void,
) {
    if user_data.is_null() {
        return;
    }
    let shared = &*(user_data as *const SessionShared);
    let detail = if !error_buf.is_null() && error_size > 0 {
        let slice = std::slice::from_raw_parts(error_buf as *const u8, error_size as usize);
        String::from_utf8_lossy(slice).trim().to_string()
    } else {
        "未知 Mojo 错误".to_string()
    };
    if let Ok(mut st) = shared.state.lock() {
        st.last_error = Some(detail);
        shared.cv.notify_all();
    }
}

fn handle_push_message(shared: &SessionShared, request_id: u32, payload: &[u8]) {
    if payload.is_empty() {
        return;
    }
    match shared.protocol {
        NativeOcrProtocol::V4Dll => {
            if request_id == REQ_V4_HAND_SHAKE {
                let supported = decode_v4_handshake(payload);
                if let Ok(mut st) = shared.state.lock() {
                    if supported {
                        st.phase = SessionPhase::Ready;
                    } else {
                        st.phase = SessionPhase::Failed;
                        st.last_error = Some("本地 OCR 组件报告不支持当前环境".into());
                    }
                    shared.cv.notify_all();
                }
            } else if request_id == REQ_V4_OCR_RESP {
                let task_hint = peek_v4_task_id(payload);
                let fallback_dims = task_hint
                    .and_then(|id| shared.state.lock().ok()?.pending_dims.remove(&id))
                    .unwrap_or((0, 0));
                if let Some((task_id, res)) = decode_v4_response(payload, fallback_dims) {
                    if let Ok(mut st) = shared.state.lock() {
                        st.completed.insert(task_id, res);
                        shared.cv.notify_all();
                    }
                }
            }
        }
        NativeOcrProtocol::V3Exe => {
            if request_id == REQ_V3_OCR_PUSH {
                let task_hint = peek_v3_task_id(payload);
                let fallback_dims = task_hint
                    .and_then(|id| shared.state.lock().ok()?.pending_dims.remove(&id))
                    .unwrap_or((0, 0));
                match decode_v3_response(payload, fallback_dims) {
                    Some(V3Message::Init(err_code)) => {
                        if let Ok(mut st) = shared.state.lock() {
                            if err_code == 0 {
                                st.phase = SessionPhase::Ready;
                            } else {
                                st.phase = SessionPhase::Failed;
                                st.last_error =
                                    Some(format!("本地 OCR v3 初始化失败（错误码 {err_code}）"));
                            }
                            shared.cv.notify_all();
                        }
                    }
                    Some(V3Message::Result(task_id, res)) => {
                        if let Ok(mut st) = shared.state.lock() {
                            st.completed.insert(task_id, res);
                            shared.cv.notify_all();
                        }
                    }
                    None => {}
                }
            }
        }
    }
}

fn normalize_bounds(result: &mut OcrResult, img_width: u32, img_height: u32) {
    // 某些版本会返回 0..=1 归一化坐标，统一换算回物理像素坐标
    let fw = img_width as f32;
    let fh = img_height as f32;
    if fw <= 1.0 || fh <= 1.0 {
        return;
    }
    let scale_rect = |r: &mut PhysicalRect| {
        if r.width == 0 && r.height == 0 {
            return;
        }
        r.x = r.x.clamp(0, img_width as i32);
        r.y = r.y.clamp(0, img_height as i32);
        r.width = r.width.min(img_width.saturating_sub(r.x.max(0) as u32));
        r.height = r.height.min(img_height.saturating_sub(r.y.max(0) as u32));
    };
    for line in &mut result.lines {
        scale_rect(&mut line.bounds);
        for word in &mut line.words {
            scale_rect(&mut word.bounds);
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn canonical_windows_path(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = resolved.to_string_lossy();
    raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string()
}

// ---------- 极简 Protobuf Wire 编解码（零第三方依赖） ----------

fn push_varint(buf: &mut Vec<u8>, mut val: u64) {
    loop {
        let byte = (val & 0x7F) as u8;
        val >>= 7;
        if val == 0 {
            buf.push(byte);
            break;
        }
        buf.push(byte | 0x80);
    }
}

fn push_tag(buf: &mut Vec<u8>, field: u32, wire_type: u8) {
    push_varint(buf, ((field as u64) << 3) | (wire_type as u64));
}

fn push_bytes_field(buf: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    push_tag(buf, field, 2);
    push_varint(buf, bytes.len() as u64);
    buf.extend_from_slice(bytes);
}

fn encode_v4_request(task_id: u64, pic_path: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(pic_path.len() + 32);
    // field 1: task_id (uint64)
    push_tag(&mut out, 1, 0);
    push_varint(&mut out, task_id);
    // field 2: pic_path (string)
    push_bytes_field(&mut out, 2, pic_path.as_bytes());
    // field 6: rt = ReqType { t1: true, t2: true, t3: false }
    let mut rt = Vec::with_capacity(6);
    push_tag(&mut rt, 1, 0);
    push_varint(&mut rt, 1);
    push_tag(&mut rt, 2, 0);
    push_varint(&mut rt, 1);
    push_tag(&mut rt, 3, 0);
    push_varint(&mut rt, 0);
    push_bytes_field(&mut out, 6, &rt);
    out
}

fn encode_v3_request(task_id: u64, pic_path: &str) -> Vec<u8> {
    let mut input = Vec::with_capacity(pic_path.len() + 8);
    push_bytes_field(&mut input, 1, pic_path.as_bytes());

    let mut out = Vec::with_capacity(input.len() + 16);
    // field 1: type = 0
    push_tag(&mut out, 1, 0);
    push_varint(&mut out, 0);
    // field 2: task_id
    push_tag(&mut out, 2, 0);
    push_varint(&mut out, task_id);
    // field 3: input
    push_bytes_field(&mut out, 3, &input);
    out
}

struct PbReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> PbReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read_varint(&mut self) -> Option<u64> {
        let mut result = 0u64;
        let mut shift = 0u32;
        while self.pos < self.data.len() && shift < 64 {
            let b = self.data[self.pos];
            self.pos += 1;
            result |= ((b & 0x7F) as u64) << shift;
            if b & 0x80 == 0 {
                return Some(result);
            }
            shift += 7;
        }
        None
    }

    fn next_tag(&mut self) -> Option<(u32, u8)> {
        if self.pos >= self.data.len() {
            return None;
        }
        let key = self.read_varint()?;
        Some(((key >> 3) as u32, (key & 7) as u8))
    }

    fn read_bytes(&mut self) -> Option<&'a [u8]> {
        let len = self.read_varint()? as usize;
        let end = self.pos.checked_add(len)?;
        if end > self.data.len() {
            return None;
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Some(slice)
    }

    fn read_f32(&mut self) -> Option<f32> {
        let end = self.pos.checked_add(4)?;
        if end > self.data.len() {
            return None;
        }
        let bytes: [u8; 4] = self.data[self.pos..end].try_into().ok()?;
        self.pos = end;
        Some(f32::from_le_bytes(bytes))
    }

    fn read_f64(&mut self) -> Option<f64> {
        let end = self.pos.checked_add(8)?;
        if end > self.data.len() {
            return None;
        }
        let bytes: [u8; 8] = self.data[self.pos..end].try_into().ok()?;
        self.pos = end;
        Some(f64::from_le_bytes(bytes))
    }

    fn skip(&mut self, wire_type: u8) -> Option<()> {
        match wire_type {
            0 => {
                self.read_varint()?;
                Some(())
            }
            1 => {
                self.pos = self.pos.checked_add(8)?;
                (self.pos <= self.data.len()).then_some(())
            }
            2 => {
                self.read_bytes()?;
                Some(())
            }
            5 => {
                self.pos = self.pos.checked_add(4)?;
                (self.pos <= self.data.len()).then_some(())
            }
            _ => None,
        }
    }
}

fn decode_v4_handshake(data: &[u8]) -> bool {
    let mut r = PbReader::new(data);
    while let Some((field, wire)) = r.next_tag() {
        if field == 1 && wire == 0 {
            if let Some(v) = r.read_varint() {
                return v != 0;
            }
        } else if r.skip(wire).is_none() {
            break;
        }
    }
    false
}

fn peek_varint_field(data: &[u8], target_field: u32) -> Option<u64> {
    let mut r = PbReader::new(data);
    while let Some((field, wire)) = r.next_tag() {
        if field == target_field && wire == 0 {
            return r.read_varint();
        }
        r.skip(wire)?;
    }
    None
}

fn peek_v4_task_id(data: &[u8]) -> Option<u64> {
    peek_varint_field(data, 1)
}

fn peek_v3_task_id(data: &[u8]) -> Option<u64> {
    peek_varint_field(data, 2)
}

fn decode_v4_response(
    data: &[u8],
    fallback_dims: (u32, u32),
) -> Option<(u64, Result<OcrResult, String>)> {
    let mut r = PbReader::new(data);
    let mut task_id: Option<u64> = None;
    let mut err_code: i32 = 0;
    let mut res_bytes: Option<&[u8]> = None;

    while let Some((field, wire)) = r.next_tag() {
        match (field, wire) {
            (1, 0) => task_id = r.read_varint(),
            (2, 0) => err_code = r.read_varint()? as i32,
            (3, 2) => res_bytes = r.read_bytes(),
            _ => r.skip(wire)?,
        }
    }

    let id = task_id?;
    if err_code != 0 {
        return Some((id, Err(format!("本地 OCR 引擎返回错误码 {err_code}"))));
    }
    let ocr = res_bytes
        .map(|b| decode_result_container(b, 3, 4, 5, fallback_dims))
        .unwrap_or_default();
    Some((id, Ok(ocr)))
}

enum V3Message {
    Init(i32),
    Result(u64, Result<OcrResult, String>),
}

fn decode_v3_response(data: &[u8], fallback_dims: (u32, u32)) -> Option<V3Message> {
    if data.is_empty() {
        return None;
    }
    let mut r = PbReader::new(data);
    // Proto3 中枚举/整数字段默认值 0 不会在线路中序列化，因此 msg_type 必须默认为 0（识别结果）。
    let mut msg_type: i32 = 0;
    let mut task_id: u64 = 0;
    let mut err_code: i32 = 0;
    let mut res_bytes: Option<&[u8]> = None;
    let mut parsed_any = false;

    while let Some((field, wire)) = r.next_tag() {
        parsed_any = true;
        match (field, wire) {
            (1, 0) => msg_type = r.read_varint()? as i32,
            (2, 0) => task_id = r.read_varint()?,
            (3, 0) => err_code = r.read_varint()? as i32,
            (4, 2) => res_bytes = r.read_bytes(),
            _ => r.skip(wire)?,
        }
    }

    if !parsed_any {
        return None;
    }

    match msg_type {
        1 => Some(V3Message::Init(err_code)),
        0 => {
            if err_code != 0 {
                Some(V3Message::Result(
                    task_id,
                    Err(format!("本地 OCR 引擎返回错误码 {err_code}")),
                ))
            } else {
                let ocr = res_bytes
                    .map(|b| decode_result_container(b, 1, 2, 3, fallback_dims))
                    .unwrap_or_default();
                Some(V3Message::Result(task_id, Ok(ocr)))
            }
        }
        _ => None,
    }
}

fn decode_result_container(
    data: &[u8],
    lines_field: u32,
    width_field: u32,
    height_field: u32,
    fallback_dims: (u32, u32),
) -> OcrResult {
    let mut r = PbReader::new(data);
    let mut raw_lines: Vec<&[u8]> = Vec::new();
    let mut img_width = 0u32;
    let mut img_height = 0u32;

    while let Some((field, wire)) = r.next_tag() {
        if field == lines_field && wire == 2 {
            if let Some(b) = r.read_bytes() {
                raw_lines.push(b);
            }
        } else if field == width_field && wire == 0 {
            if let Some(v) = r.read_varint() {
                img_width = v as u32;
            }
        } else if field == height_field && wire == 0 {
            if let Some(v) = r.read_varint() {
                img_height = v as u32;
            }
        } else if r.skip(wire).is_none() {
            break;
        }
    }

    // 微信 3.9 响应体中的宽高字段常为 0；此时回退为实际输入图像尺寸，确保 [0,1] 归一化坐标正确还原。
    if img_width <= 2 || img_height <= 2 {
        img_width = fallback_dims.0;
        img_height = fallback_dims.1;
    }

    let lines = raw_lines
        .into_iter()
        .filter_map(|b| decode_ocr_line(b, img_width, img_height))
        .collect();
    OcrResult { lines }
}

fn decode_ocr_line(data: &[u8], img_width: u32, img_height: u32) -> Option<OcrLine> {
    let mut r = PbReader::new(data);
    let mut text = String::new();
    let mut left = 0.0f32;
    let mut top = 0.0f32;
    let mut right = 0.0f32;
    let mut bottom = 0.0f32;
    let mut line_box: Option<(f32, f32, f32, f32)> = None;
    let mut words = Vec::new();

    while let Some((field, wire)) = r.next_tag() {
        match (field, wire) {
            (1, 2) => {
                if let Some(b) = r.read_bytes() {
                    line_box = decode_box(b);
                }
            }
            (2, 2) => {
                if let Some(b) = r.read_bytes() {
                    text = String::from_utf8_lossy(b).into_owned();
                }
            }
            (4, 2) => {
                if let Some(b) = r.read_bytes() {
                    if let Some(word) = decode_char_block(b, img_width, img_height) {
                        words.push(word);
                    }
                }
            }
            (5, 5) => left = r.read_f32()?,
            (5, 1) => left = r.read_f64()? as f32,
            (6, 5) => top = r.read_f32()?,
            (6, 1) => top = r.read_f64()? as f32,
            (7, 5) => right = r.read_f32()?,
            (7, 1) => right = r.read_f64()? as f32,
            (8, 5) => bottom = r.read_f32()?,
            (8, 1) => bottom = r.read_f64()? as f32,
            _ => r.skip(wire)?,
        }
    }

    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (l, t, ri, b) = if right > left && bottom > top {
        (left, top, right, bottom)
    } else {
        line_box.unwrap_or((0.0, 0.0, 0.0, 0.0))
    };

    Some(OcrLine {
        text: trimmed.to_string(),
        bounds: float_box_to_rect(l, t, ri, b, img_width, img_height),
        words,
    })
}

fn decode_char_block(data: &[u8], img_width: u32, img_height: u32) -> Option<OcrWord> {
    let mut r = PbReader::new(data);
    let mut chars = String::new();
    let mut char_box: Option<(f32, f32, f32, f32)> = None;

    while let Some((field, wire)) = r.next_tag() {
        match (field, wire) {
            (1, 2) => {
                if let Some(b) = r.read_bytes() {
                    char_box = decode_box(b);
                }
            }
            (2, 2) => {
                if let Some(b) = r.read_bytes() {
                    chars = String::from_utf8_lossy(b).into_owned();
                }
            }
            _ => r.skip(wire)?,
        }
    }

    if chars.is_empty() {
        return None;
    }
    let (l, t, ri, b) = char_box?;
    Some(OcrWord {
        text: chars,
        bounds: float_box_to_rect(l, t, ri, b, img_width, img_height),
    })
}

fn decode_box(data: &[u8]) -> Option<(f32, f32, f32, f32)> {
    let mut r = PbReader::new(data);
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut count = 0u32;

    while let Some((field, wire)) = r.next_tag() {
        if (1..=4).contains(&field) && wire == 2 {
            if let Some(pb) = r.read_bytes() {
                if let Some((x, y)) = decode_point(pb) {
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                    count += 1;
                }
            }
        } else if r.skip(wire).is_none() {
            break;
        }
    }

    (count > 0 && max_x >= min_x && max_y >= min_y).then_some((min_x, min_y, max_x, max_y))
}

fn decode_point(data: &[u8]) -> Option<(f32, f32)> {
    let mut r = PbReader::new(data);
    let mut x = 0.0f32;
    let mut y = 0.0f32;
    let mut got = false;
    while let Some((field, wire)) = r.next_tag() {
        match (field, wire) {
            (1, 5) => {
                x = r.read_f32()?;
                got = true;
            }
            (1, 1) => {
                x = r.read_f64()? as f32;
                got = true;
            }
            (2, 5) => {
                y = r.read_f32()?;
                got = true;
            }
            (2, 1) => {
                y = r.read_f64()? as f32;
                got = true;
            }
            _ => r.skip(wire)?,
        }
    }
    got.then_some((x, y))
}

fn float_box_to_rect(
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    img_width: u32,
    img_height: u32,
) -> PhysicalRect {
    if right <= left || bottom <= top {
        return PhysicalRect::new(0, 0, 0, 0);
    }
    // 兼容归一化 [0, 1] 与像素坐标两种返回形式
    let is_normalized = right <= 1.05 && bottom <= 1.05 && img_width > 2 && img_height > 2;
    let (sx, sy) = if is_normalized {
        (img_width as f32, img_height as f32)
    } else {
        (1.0, 1.0)
    };
    let x1 = (left * sx).round().max(0.0) as i32;
    let y1 = (top * sy).round().max(0.0) as i32;
    let x2 = (right * sx).round().max(x1 as f32) as i32;
    let y2 = (bottom * sy).round().max(y1 as f32) as i32;
    PhysicalRect::new(x1, y1, (x2 - x1).max(1) as u32, (y2 - y1).max(1) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_v4_request_and_decodes_v4_response() {
        let req = encode_v4_request(7, r"C:\tmp\sample.png");
        assert!(!req.is_empty());

        // 构造一个模拟的 OCRResultLine（text="RustPin", left=10, top=20, right=110, bottom=50）
        let mut line = Vec::new();
        push_bytes_field(&mut line, 2, b"RustPin");
        for (field, val) in [(5u32, 10.0f32), (6, 20.0), (7, 110.0), (8, 50.0)] {
            push_tag(&mut line, field, 5);
            line.extend_from_slice(&val.to_le_bytes());
        }

        let mut info = Vec::new();
        push_bytes_field(&mut info, 3, &line);
        push_tag(&mut info, 4, 0);
        push_varint(&mut info, 800);
        push_tag(&mut info, 5, 0);
        push_varint(&mut info, 600);

        let mut resp = Vec::new();
        push_tag(&mut resp, 1, 0);
        push_varint(&mut resp, 7);
        push_tag(&mut resp, 2, 0);
        push_varint(&mut resp, 0);
        push_bytes_field(&mut resp, 3, &info);

        let (task_id, decoded) = decode_v4_response(&resp, (800, 600)).expect("应成功解析 v4 响应");
        assert_eq!(task_id, 7);
        let ocr = decoded.expect("err_code=0 应返回识别结果");
        assert_eq!(ocr.lines.len(), 1);
        assert_eq!(ocr.lines[0].text, "RustPin");
        assert_eq!(ocr.lines[0].bounds, PhysicalRect::new(10, 20, 100, 30));
    }

    #[test]
    fn decodes_v3_proto3_omitted_zero_type_and_normalized_boxes() {
        // Proto3 省略 type=0 且 OcrResult 宽高为 0 时，应正确解析并利用图像尺寸还原归一化坐标。
        let mut line = Vec::new();
        push_bytes_field(&mut line, 2, "微信3.9识别".as_bytes());
        for (field, val) in [(5u32, 0.1f32), (6, 0.2), (7, 0.6), (8, 0.4)] {
            push_tag(&mut line, field, 5);
            line.extend_from_slice(&val.to_le_bytes());
        }

        let mut ocr_res = Vec::new();
        push_bytes_field(&mut ocr_res, 1, &line);

        let mut resp = Vec::new();
        // 故意省略 field 1 (type = 0)
        push_tag(&mut resp, 2, 0);
        push_varint(&mut resp, 42);
        push_bytes_field(&mut resp, 4, &ocr_res);

        match decode_v3_response(&resp, (1000, 500)).expect("应成功解析 v3 响应") {
            V3Message::Result(id, Ok(ocr)) => {
                assert_eq!(id, 42);
                assert_eq!(ocr.lines.len(), 1);
                assert_eq!(ocr.lines[0].text, "微信3.9识别");
                assert_eq!(ocr.lines[0].bounds, PhysicalRect::new(100, 100, 500, 100));
            }
            _ => panic!("期望解析为 V3Message::Result"),
        }

        // 同时验证 Init 握手消息 (type=1, err_code=0)
        let mut init_msg = Vec::new();
        push_tag(&mut init_msg, 1, 0);
        push_varint(&mut init_msg, 1);
        assert!(matches!(
            decode_v3_response(&init_msg, (0, 0)),
            Some(V3Message::Init(0))
        ));
    }

    #[test]
    fn decodes_v4_handshake_flag() {
        let mut msg = Vec::new();
        push_tag(&mut msg, 1, 0);
        push_varint(&mut msg, 1);
        assert!(decode_v4_handshake(&msg));
    }

    #[test]
    #[ignore]
    fn live_local_wxocr_smoke_test() {
        let detected = crate::detect_local_ocr_paths();
        let ocr = detected.ocr_exe_path.expect("未检测到本地 OCR 组件");
        let dir = detected.runtime_dir.expect("未检测到运行库目录");
        let spec = resolve_native_launch(&ocr, &dir).expect("未满足内置直连条件");
        let sample = std::env::var("RUSTPIN_OCR_SAMPLE").expect("请设置 RUSTPIN_OCR_SAMPLE");
        let res = recognize_image_native(&spec, Path::new(&sample), 1000, 1000)
            .expect("内置直连 OCR 识别失败");
        assert!(!res.lines.is_empty(), "识别结果不应为空");
        for line in &res.lines {
            println!(
                "LINE [{:?}] ({} words): {}",
                line.bounds,
                line.words.len(),
                line.text
            );
        }
    }
}
