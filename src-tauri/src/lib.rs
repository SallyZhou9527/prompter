use std::{
    ffi::{CStr, CString},
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::raw::{c_char, c_float, c_int},
    path::{Path, PathBuf},
    ptr::NonNull,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    Device, Sample, SampleFormat, SizedSample, Stream,
};
use libloading::{Library, Symbol};
use rubato::{FftFixedInOut, Resampler};
use serde::{Deserialize, Serialize};
use sherpa_onnx::{OnlineRecognizer, OnlineRecognizerConfig};
use tauri::{Emitter, Manager, PhysicalPosition, PhysicalSize, State, WindowEvent};
use zip::ZipArchive;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AudioDeviceInfo {
    id: String,
    name: String,
    is_default: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AudioLevelPayload {
    device_id: String,
    level: f32,
    clipping: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AsrResultPayload {
    text: String,
    is_final: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AsrDebugPayload {
    message: String,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct AsrSnapshot {
    partial_text: String,
    final_text: String,
    debug_messages: Vec<String>,
    sequence: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AsrBackendStatus {
    id: String,
    name: String,
    ready: bool,
    detail: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ImportedScript {
    source_type: String,
    source_name: String,
    summary: String,
    text: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DisplayPosition {
    x: i32,
    y: i32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DisplaySize {
    width: u32,
    height: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DisplayInfo {
    id: String,
    name: String,
    is_primary: bool,
    position: DisplayPosition,
    size: DisplaySize,
    scale_factor: f64,
}

fn debug_log(message: impl AsRef<str>) {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or_default();
    let line = format!("[{timestamp:.3}] {}\n", message.as_ref());

    eprint!("{line}");

    let log_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("prompter-debug.log");

    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = file.write_all(line.as_bytes());
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum AsrBackendKind {
    SherpaOnnx,
    Vosk,
}

#[derive(Default)]
struct AudioMonitorState {
    stop_flag: std::sync::Mutex<Option<Arc<AtomicBool>>>,
}

#[derive(Default)]
struct AudioDiagnosticsState {
    stop_flag: std::sync::Mutex<Option<Arc<AtomicBool>>>,
}

#[derive(Default)]
struct AsrState {
    snapshot: std::sync::Mutex<AsrSnapshot>,
}

#[derive(Clone)]
struct SherpaModelFiles {
    encoder: PathBuf,
    decoder: PathBuf,
    joiner: PathBuf,
    tokens: PathBuf,
}

#[derive(Debug, Deserialize)]
struct VoskPartialResult {
    #[serde(default)]
    partial: String,
}

#[derive(Debug, Deserialize)]
struct VoskCompleteResult {
    #[serde(default)]
    text: String,
}

struct VoskRuntime {
    _library: Library,
    model_new: unsafe extern "C" fn(*const c_char) -> *mut VoskModelRaw,
    model_free: unsafe extern "C" fn(*mut VoskModelRaw),
    recognizer_new: unsafe extern "C" fn(*mut VoskModelRaw, c_float) -> *mut VoskRecognizerRaw,
    recognizer_free: unsafe extern "C" fn(*mut VoskRecognizerRaw),
    recognizer_accept_waveform:
        unsafe extern "C" fn(*mut VoskRecognizerRaw, *const c_char, c_int) -> c_int,
    recognizer_result: unsafe extern "C" fn(*mut VoskRecognizerRaw) -> *const c_char,
    recognizer_partial_result: unsafe extern "C" fn(*mut VoskRecognizerRaw) -> *const c_char,
    recognizer_final_result: unsafe extern "C" fn(*mut VoskRecognizerRaw) -> *const c_char,
}

#[repr(C)]
struct VoskModelRaw {
    _private: [u8; 0],
}

#[repr(C)]
struct VoskRecognizerRaw {
    _private: [u8; 0],
}

struct LoadedVoskModel<'a> {
    runtime: &'a VoskRuntime,
    ptr: NonNull<VoskModelRaw>,
}

struct LoadedVoskRecognizer<'a> {
    runtime: &'a VoskRuntime,
    ptr: NonNull<VoskRecognizerRaw>,
}

struct AudioResampler {
    input_sample_rate: u32,
    inner: Option<FftFixedInOut<f32>>,
    input_buffer: Vec<f32>,
    input_frames_next: usize,
}

impl VoskRuntime {
    fn load(path: PathBuf) -> Result<Self, String> {
        let library = unsafe { Library::new(&path) }
            .map_err(|error| format!("{} ({})", error, path.display()))?;

        unsafe {
            let model_new = load_symbol(&library, b"vosk_model_new\0")?;
            let model_free = load_symbol(&library, b"vosk_model_free\0")?;
            let recognizer_new = load_symbol(&library, b"vosk_recognizer_new\0")?;
            let recognizer_free = load_symbol(&library, b"vosk_recognizer_free\0")?;
            let recognizer_accept_waveform =
                load_symbol(&library, b"vosk_recognizer_accept_waveform_s\0")?;
            let recognizer_result = load_symbol(&library, b"vosk_recognizer_result\0")?;
            let recognizer_partial_result =
                load_symbol(&library, b"vosk_recognizer_partial_result\0")?;
            let recognizer_final_result = load_symbol(&library, b"vosk_recognizer_final_result\0")?;

            Ok(Self {
                _library: library,
                model_new,
                model_free,
                recognizer_new,
                recognizer_free,
                recognizer_accept_waveform,
                recognizer_result,
                recognizer_partial_result,
                recognizer_final_result,
            })
        }
    }

    fn create_model(&self, model_path: &str) -> Option<LoadedVoskModel<'_>> {
        let model_path = CString::new(model_path).ok()?;
        let ptr = unsafe { (self.model_new)(model_path.as_ptr()) };

        Some(LoadedVoskModel {
            runtime: self,
            ptr: NonNull::new(ptr)?,
        })
    }

    fn create_recognizer<'a>(
        &'a self,
        model: &LoadedVoskModel<'a>,
        sample_rate: f32,
    ) -> Option<LoadedVoskRecognizer<'a>> {
        let ptr = unsafe { (self.recognizer_new)(model.ptr.as_ptr(), sample_rate) };

        Some(LoadedVoskRecognizer {
            runtime: self,
            ptr: NonNull::new(ptr)?,
        })
    }
}

unsafe fn load_symbol<T: Copy>(library: &Library, name: &[u8]) -> Result<T, String> {
    let symbol: Symbol<'_, T> = library
        .get(name)
        .map_err(|error| format!("missing symbol {}: {error}", String::from_utf8_lossy(name)))?;
    Ok(*symbol)
}

impl LoadedVoskRecognizer<'_> {
    fn accept_waveform(&mut self, samples: &[i16]) -> Option<i32> {
        let samples_len = c_int::try_from(samples.len()).ok()?;
        let result = unsafe {
            (self.runtime.recognizer_accept_waveform)(
                self.ptr.as_ptr(),
                samples.as_ptr().cast::<c_char>(),
                samples_len,
            )
        };
        Some(result)
    }

    fn partial_text(&mut self) -> Option<String> {
        let ptr = unsafe { (self.runtime.recognizer_partial_result)(self.ptr.as_ptr()) };
        parse_vosk_json::<VoskPartialResult>(ptr).map(|result| result.partial.trim().to_string())
    }

    fn result_text(&mut self) -> Option<String> {
        let ptr = unsafe { (self.runtime.recognizer_result)(self.ptr.as_ptr()) };
        parse_vosk_json::<VoskCompleteResult>(ptr).and_then(|result| {
            let text = result.text.trim().to_string();
            (!text.is_empty()).then_some(text)
        })
    }

    fn final_text(&mut self) -> Option<String> {
        let ptr = unsafe { (self.runtime.recognizer_final_result)(self.ptr.as_ptr()) };
        parse_vosk_json::<VoskCompleteResult>(ptr).and_then(|result| {
            let text = result.text.trim().to_string();
            (!text.is_empty()).then_some(text)
        })
    }
}

fn parse_vosk_json<T: for<'de> Deserialize<'de>>(ptr: *const c_char) -> Option<T> {
    if ptr.is_null() {
        return None;
    }

    let text = unsafe { CStr::from_ptr(ptr) }.to_str().ok()?;
    serde_json::from_str(text).ok()
}

impl Drop for LoadedVoskModel<'_> {
    fn drop(&mut self) {
        unsafe {
            (self.runtime.model_free)(self.ptr.as_ptr());
        }
    }
}

impl Drop for LoadedVoskRecognizer<'_> {
    fn drop(&mut self) {
        unsafe {
            (self.runtime.recognizer_free)(self.ptr.as_ptr());
        }
    }
}

#[tauri::command]
fn list_audio_devices() -> Result<Vec<AudioDeviceInfo>, String> {
    let host = cpal::default_host();
    enumerate_audio_input_devices(&host)
        .map(|devices| devices.into_iter().map(|(info, _)| info).collect())
}

fn enumerate_audio_input_devices(
    host: &cpal::Host,
) -> Result<Vec<(AudioDeviceInfo, Device)>, String> {
    let default_name = host
        .default_input_device()
        .and_then(|device| device.name().ok());
    let devices = host
        .input_devices()
        .map_err(|error| format!("cannot enumerate input devices: {error}"))?;

    let mut results = Vec::new();

    for (index, device) in devices.enumerate() {
        let name = device
            .name()
            .unwrap_or_else(|_| format!("Input Device {}", index + 1));
        let is_default = default_name.as_ref() == Some(&name);

        let info = AudioDeviceInfo {
            id: if is_default {
                "default".to_string()
            } else {
                format!("input:{index}:{name}")
            },
            name,
            is_default,
        };

        results.push((info, device));
    }

    Ok(results)
}

#[tauri::command]
fn list_asr_backends() -> Vec<AsrBackendStatus> {
    let sherpa_ready = find_sherpa_model_files().is_some();
    let vosk_ready = find_vosk_model_dir().is_some() && find_vosk_runtime_dir().is_some();

    vec![
        AsrBackendStatus {
            id: "sherpa-onnx".to_string(),
            name: "sherpa-onnx streaming".to_string(),
            ready: sherpa_ready,
            detail: if sherpa_ready {
                "Found ONNX transducer model under models/asr".to_string()
            } else {
                "Missing encoder/decoder/joiner/tokens.txt".to_string()
            },
        },
        AsrBackendStatus {
            id: "vosk".to_string(),
            name: "Vosk".to_string(),
            ready: vosk_ready,
            detail: match (find_vosk_model_dir(), find_vosk_runtime_dir()) {
                (Some(_), Some(_)) => "Found Vosk model and libvosk runtime".to_string(),
                (None, Some(_)) => "Missing Vosk model under models/vosk/model".to_string(),
                (Some(_), None) => "Missing libvosk runtime under models/vosk/lib".to_string(),
                (None, None) => "Missing Vosk model and libvosk runtime".to_string(),
            },
        },
    ]
}

#[tauri::command]
fn check_asr_model(backend: AsrBackendKind) -> bool {
    match backend {
        AsrBackendKind::SherpaOnnx => find_sherpa_model_files().is_some(),
        AsrBackendKind::Vosk => {
            find_vosk_model_dir().is_some() && find_vosk_runtime_dir().is_some()
        }
    }
}

#[tauri::command]
fn start_audio_monitor(
    app: tauri::AppHandle,
    state: State<'_, AudioMonitorState>,
    diagnostics_state: State<'_, AudioDiagnosticsState>,
    asr_state: State<'_, AsrState>,
    device_id: String,
    backend: AsrBackendKind,
) -> Result<(), String> {
    stop_audio_monitor_inner(state.inner())?;
    stop_input_diagnostics_inner(diagnostics_state.inner())?;
    reset_asr_snapshot(asr_state.inner());

    let host = cpal::default_host();
    let device = find_input_device(&host, &device_id)?;
    let config = device
        .default_input_config()
        .map_err(|error| format!("cannot read default input config: {error}"))?;

    let stop_flag = Arc::new(AtomicBool::new(false));
    let thread_stop_flag = Arc::clone(&stop_flag);

    {
        let mut guard = state
            .stop_flag
            .lock()
            .map_err(|_| "audio monitor state lock poisoned".to_string())?;
        *guard = Some(stop_flag);
    }

    std::thread::spawn(move || {
        if let Err(error) =
            run_audio_loop(app, device_id, device, config, backend, thread_stop_flag)
        {
            eprintln!("audio monitor stopped: {error}");
        }
    });

    Ok(())
}

#[tauri::command]
fn stop_audio_monitor(state: State<'_, AudioMonitorState>) -> Result<(), String> {
    stop_audio_monitor_inner(state.inner())
}

#[tauri::command]
fn start_input_diagnostics(
    app: tauri::AppHandle,
    state: State<'_, AudioDiagnosticsState>,
) -> Result<(), String> {
    stop_input_diagnostics_inner(state.inner())?;

    let host = cpal::default_host();
    let devices = enumerate_audio_input_devices(&host)?;
    let stop_flag = Arc::new(AtomicBool::new(false));
    let thread_stop_flag = Arc::clone(&stop_flag);

    {
        let mut guard = state
            .stop_flag
            .lock()
            .map_err(|_| "audio diagnostics state lock poisoned".to_string())?;
        *guard = Some(stop_flag);
    }

    std::thread::spawn(move || {
        run_input_diagnostics_loop(app, devices, thread_stop_flag);
    });

    Ok(())
}

#[tauri::command]
fn stop_input_diagnostics(state: State<'_, AudioDiagnosticsState>) -> Result<(), String> {
    stop_input_diagnostics_inner(state.inner())
}

#[tauri::command]
fn get_asr_snapshot(state: State<'_, AsrState>) -> Result<AsrSnapshot, String> {
    state
        .snapshot
        .lock()
        .map(|snapshot| snapshot.clone())
        .map_err(|_| "ASR state lock poisoned".to_string())
}

#[tauri::command]
fn import_script_file(path: String) -> Result<ImportedScript, String> {
    let path = PathBuf::from(path);
    let source_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("script")
        .to_string();
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    match extension.as_str() {
        "txt" | "md" => import_text_script(&path, &source_name, &extension),
        "pptx" => import_pptx_notes(&path, &source_name),
        "docx" => import_docx_document(&path, &source_name),
        _ => Err("仅支持 TXT、MD、PPTX 和 DOCX 文件。".to_string()),
    }
}

#[tauri::command]
fn frontend_debug(window: tauri::Window, message: String) {
    debug_log(format!(
        "frontend_debug window={} message={}",
        window.label(),
        message
    ));
}

#[tauri::command]
fn list_displays(app: tauri::AppHandle) -> Result<Vec<DisplayInfo>, String> {
    let primary_monitor = app
        .primary_monitor()
        .map_err(|error| format!("failed to read primary monitor: {error}"))?;
    let primary_position = primary_monitor.as_ref().map(|monitor| monitor.position());
    let primary_size = primary_monitor.as_ref().map(|monitor| monitor.size());
    let monitors = app
        .available_monitors()
        .map_err(|error| format!("failed to read displays: {error}"))?;

    Ok(monitors
        .into_iter()
        .enumerate()
        .map(|(index, monitor)| {
            let position = monitor.position();
            let size = monitor.size();
            let is_primary = primary_position == Some(position) && primary_size == Some(size);
            let name = monitor
                .name()
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("Display {}", index + 1));
            let id = display_id(index, &name, position, size, monitor.scale_factor());

            DisplayInfo {
                id,
                name,
                is_primary,
                position: DisplayPosition {
                    x: position.x,
                    y: position.y,
                },
                size: DisplaySize {
                    width: size.width,
                    height: size.height,
                },
                scale_factor: monitor.scale_factor(),
            }
        })
        .collect())
}

#[tauri::command]
fn show_caption_window(
    app: tauri::AppHandle,
    target_display_id: Option<String>,
) -> Result<(), String> {
    debug_log("show_caption_window called");

    let window = app
        .get_webview_window("caption")
        .ok_or_else(|| "caption window was not created from tauri.conf.json".to_string())?;

    if let Some(target_monitor) = find_monitor_by_id(&app, target_display_id.as_deref())? {
        let position = target_monitor.position();
        let size = target_monitor.size();
        window
            .set_fullscreen(false)
            .map_err(|error| format!("caption window fullscreen reset failed: {error}"))?;
        window
            .set_position(PhysicalPosition::new(position.x, position.y))
            .map_err(|error| format!("caption window position failed: {error}"))?;
        window
            .set_size(PhysicalSize::new(size.width, size.height))
            .map_err(|error| format!("caption window size failed: {error}"))?;
        window
            .set_fullscreen(true)
            .map_err(|error| format!("caption window fullscreen failed: {error}"))?;
    }

    debug_log("caption window found; showing and focusing");
    window.show().map_err(|error| {
        let error = error.to_string();
        debug_log(format!("caption window show failed: {error}"));
        error
    })?;

    debug_log("caption window show requested successfully");
    Ok(())
}

#[tauri::command]
fn close_caption_window(app: tauri::AppHandle) -> Result<(), String> {
    debug_log("close_caption_window called");
    let window = app
        .get_webview_window("caption")
        .ok_or_else(|| "caption window was not created from tauri.conf.json".to_string())?;

    close_caption_session(&app, &window)
}

fn find_monitor_by_id(
    app: &tauri::AppHandle,
    target_display_id: Option<&str>,
) -> Result<Option<tauri::Monitor>, String> {
    let monitors = app
        .available_monitors()
        .map_err(|error| format!("failed to read displays: {error}"))?;

    if monitors.is_empty() {
        return Ok(None);
    }

    if let Some(target_display_id) = target_display_id {
        for (index, monitor) in monitors.iter().enumerate() {
            let name = monitor
                .name()
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("Display {}", index + 1));
            let id = display_id(
                index,
                &name,
                monitor.position(),
                monitor.size(),
                monitor.scale_factor(),
            );
            if id == target_display_id {
                return Ok(Some(monitor.clone()));
            }
        }
    }

    if let Some(primary) = app
        .primary_monitor()
        .map_err(|error| format!("failed to read primary monitor: {error}"))?
    {
        return Ok(Some(primary));
    }

    Ok(monitors.into_iter().next())
}

fn display_id(
    index: usize,
    name: &str,
    position: &PhysicalPosition<i32>,
    size: &PhysicalSize<u32>,
    scale_factor: f64,
) -> String {
    format!(
        "{}:{}:{}:{}:{}:{}:{}",
        index, name, position.x, position.y, size.width, size.height, scale_factor
    )
}

fn close_caption_session(
    app: &tauri::AppHandle,
    window: &tauri::WebviewWindow,
) -> Result<(), String> {
    if let Err(error) = stop_audio_monitor_inner(app.state::<AudioMonitorState>().inner()) {
        debug_log(format!(
            "failed to stop monitor while closing caption window: {error}"
        ));
    }

    if let Err(error) = window.set_fullscreen(false) {
        debug_log(format!(
            "failed to leave fullscreen while closing caption window: {error}"
        ));
    }

    window.hide().map_err(|error| {
        let error = error.to_string();
        debug_log(format!("failed to hide caption window: {error}"));
        error
    })?;

    let _ = app.emit_to("main", "caption-window-closed", ());
    Ok(())
}

fn attach_caption_window_debug(app: tauri::AppHandle, window: tauri::WebviewWindow) {
    let window_for_event = window.clone();

    window.on_window_event(move |event| match event {
        WindowEvent::CloseRequested { api, .. } => {
            debug_log("caption window close requested");
            api.prevent_close();

            if let Err(error) = close_caption_session(&app, &window_for_event) {
                debug_log(format!("failed to close caption session: {error}"));
            }
        }
        WindowEvent::Destroyed => debug_log("caption window destroyed"),
        WindowEvent::Focused(focused) => debug_log(format!("caption window focused={focused}")),
        WindowEvent::Resized(size) => debug_log(format!(
            "caption window resized width={} height={}",
            size.width, size.height
        )),
        _ => {}
    });
}

fn attach_main_window_shutdown(app: tauri::AppHandle, window: tauri::WebviewWindow) {
    window.on_window_event(move |event| {
        if let WindowEvent::CloseRequested { api, .. } = event {
            debug_log("main window close requested; exiting app");
            api.prevent_close();

            if let Err(error) = stop_audio_monitor_inner(app.state::<AudioMonitorState>().inner()) {
                debug_log(format!(
                    "failed to stop monitor while exiting app: {error}"
                ));
            }

            if let Err(error) =
                stop_input_diagnostics_inner(app.state::<AudioDiagnosticsState>().inner())
            {
                debug_log(format!(
                    "failed to stop diagnostics while exiting app: {error}"
                ));
            }

            app.exit(0);
        }
    });
}

fn import_text_script(
    path: &Path,
    source_name: &str,
    extension: &str,
) -> Result<ImportedScript, String> {
    let text =
        std::fs::read_to_string(path).map_err(|error| format!("读取稿件文件失败：{error}"))?;
    let line_count = text.lines().filter(|line| !line.trim().is_empty()).count();

    Ok(ImportedScript {
        source_type: extension.to_string(),
        source_name: source_name.to_string(),
        summary: format!("已从 {source_name} 导入 {line_count} 行有效文本。"),
        text,
    })
}

fn import_pptx_notes(path: &Path, source_name: &str) -> Result<ImportedScript, String> {
    let file = File::open(path).map_err(|error| format!("打开 PPTX 文件失败：{error}"))?;
    let mut archive =
        ZipArchive::new(file).map_err(|error| format!("读取 PPTX 压缩包失败：{error}"))?;
    let mut note_paths = Vec::new();

    for index in 0..archive.len() {
        let file = archive
            .by_index(index)
            .map_err(|error| format!("检查 PPTX 条目失败：{error}"))?;
        let name = file.name().replace('\\', "/");
        if name.starts_with("ppt/notesSlides/notesSlide") && name.ends_with(".xml") {
            note_paths.push(name);
        }
    }

    note_paths.sort_by_key(|name| pptx_slide_number(name));

    let mut sections = Vec::new();
    for note_path in &note_paths {
        let mut xml = String::new();
        archive
            .by_name(note_path)
            .map_err(|error| format!("读取 {note_path} 失败：{error}"))?
            .read_to_string(&mut xml)
            .map_err(|error| format!("解码 {note_path} 失败：{error}"))?;

        let text = extract_pptx_xml_text(&xml);
        if text.trim().is_empty() {
            continue;
        }

        let slide_number = pptx_slide_number(note_path).unwrap_or(sections.len() + 1);
        sections.push(format!("Slide {slide_number}\n{text}"));
    }

    if sections.is_empty() {
        return Err("这个 PPTX 文件里没有找到演讲者备注。".to_string());
    }

    let text = sections.join("\n\n");
    Ok(ImportedScript {
        source_type: "pptx".to_string(),
        source_name: source_name.to_string(),
        summary: format!("已从 {source_name} 导入 {} 页幻灯片备注。", sections.len()),
        text,
    })
}

fn import_docx_document(path: &Path, source_name: &str) -> Result<ImportedScript, String> {
    let file = File::open(path).map_err(|error| format!("打开 DOCX 文件失败：{error}"))?;
    let mut archive =
        ZipArchive::new(file).map_err(|error| format!("读取 DOCX 压缩包失败：{error}"))?;

    let mut xml = String::new();
    archive
        .by_name("word/document.xml")
        .map_err(|error| format!("读取 DOCX 正文失败：{error}"))?
        .read_to_string(&mut xml)
        .map_err(|error| format!("解码 DOCX 正文失败：{error}"))?;

    let text = extract_docx_xml_text(&xml);
    if text.trim().is_empty() {
        return Err("这个 DOCX 文件里没有找到可导入的正文。".to_string());
    }

    let line_count = text.lines().filter(|line| !line.trim().is_empty()).count();
    Ok(ImportedScript {
        source_type: "docx".to_string(),
        source_name: source_name.to_string(),
        summary: format!("已从 {source_name} 导入 {line_count} 段正文。"),
        text,
    })
}

fn pptx_slide_number(name: &str) -> Option<usize> {
    let file_name = name.rsplit('/').next()?;
    let number = file_name.strip_prefix("notesSlide")?.strip_suffix(".xml")?;
    number.parse().ok()
}

fn extract_pptx_xml_text(xml: &str) -> String {
    let mut reader = quick_xml::Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut text_runs = Vec::new();

    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Text(event)) => {
                if let Ok(text) = event.decode() {
                    let text = text.trim();
                    if !text.is_empty() {
                        text_runs.push(text.to_string());
                    }
                }
            }
            Ok(quick_xml::events::Event::Eof) => break,
            Err(error) => {
                debug_log(format!("PPTX XML parse warning: {error}"));
                break;
            }
            _ => {}
        }
    }

    collapse_imported_lines(&text_runs)
}

fn extract_docx_xml_text(xml: &str) -> String {
    let mut reader = quick_xml::Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut paragraphs = Vec::new();
    let mut current = String::new();

    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Text(event)) => {
                if let Ok(text) = event.decode() {
                    current.push_str(text.as_ref());
                }
            }
            Ok(quick_xml::events::Event::Empty(event)) => match xml_local_name(event.name().as_ref()) {
                b"tab" => current.push('\t'),
                b"br" | b"cr" => current.push('\n'),
                _ => {}
            },
            Ok(quick_xml::events::Event::End(event)) => {
                if xml_local_name(event.name().as_ref()) == b"p" {
                    let paragraph = current.trim();
                    if !paragraph.is_empty() {
                        paragraphs.push(paragraph.to_string());
                    }
                    current.clear();
                }
            }
            Ok(quick_xml::events::Event::Eof) => break,
            Err(error) => {
                debug_log(format!("DOCX XML parse warning: {error}"));
                break;
            }
            _ => {}
        }
    }

    if !current.trim().is_empty() {
        paragraphs.push(current.trim().to_string());
    }

    collapse_imported_lines(&paragraphs)
}

fn xml_local_name(name: &[u8]) -> &[u8] {
    name.rsplit(|byte| *byte == b':').next().unwrap_or(name)
}

fn collapse_imported_lines(lines: &[String]) -> String {
    let mut result = Vec::new();

    for line in lines {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if result
            .last()
            .map(|last: &String| last == line)
            .unwrap_or(false)
        {
            continue;
        }
        result.push(line.to_string());
    }

    result.join("\n")
}

fn reset_asr_snapshot(state: &AsrState) {
    if let Ok(mut snapshot) = state.snapshot.lock() {
        *snapshot = AsrSnapshot::default();
    }
}

fn stop_audio_monitor_inner(state: &AudioMonitorState) -> Result<(), String> {
    let mut guard = state
        .stop_flag
        .lock()
        .map_err(|_| "audio monitor state lock poisoned".to_string())?;

    if let Some(flag) = guard.take() {
        flag.store(true, Ordering::Relaxed);
    }

    Ok(())
}

fn stop_input_diagnostics_inner(state: &AudioDiagnosticsState) -> Result<(), String> {
    let mut guard = state
        .stop_flag
        .lock()
        .map_err(|_| "audio diagnostics state lock poisoned".to_string())?;

    if let Some(flag) = guard.take() {
        flag.store(true, Ordering::Relaxed);
    }

    Ok(())
}

fn find_input_device(host: &cpal::Host, device_id: &str) -> Result<Device, String> {
    if device_id == "default" {
        return host
            .default_input_device()
            .ok_or_else(|| "default input device not found".to_string());
    }

    let target_name = device_id
        .split_once(':')
        .and_then(|(_, rest)| rest.split_once(':'))
        .map(|(_, name)| name)
        .ok_or_else(|| format!("invalid device id: {device_id}"))?;

    let mut devices = host
        .input_devices()
        .map_err(|error| format!("cannot enumerate input devices: {error}"))?;

    devices
        .find(|device| device.name().ok().as_deref() == Some(target_name))
        .ok_or_else(|| format!("input device not found: {target_name}"))
}

fn run_audio_loop(
    app: tauri::AppHandle,
    device_id: String,
    device: Device,
    config: cpal::SupportedStreamConfig,
    backend: AsrBackendKind,
    stop_flag: Arc<AtomicBool>,
) -> Result<(), String> {
    let (audio_sender, audio_receiver) = mpsc::channel::<Vec<f32>>();
    let sample_rate = config.sample_rate().0;
    let asr_app = app.clone();
    let asr_stop_flag = Arc::clone(&stop_flag);

    std::thread::spawn(move || {
        run_asr_loop(asr_app, audio_receiver, sample_rate, backend, asr_stop_flag);
    });

    let stream = build_audio_stream(app, device_id, device, config, audio_sender)?;
    stream
        .play()
        .map_err(|error| format!("cannot start audio stream: {error}"))?;

    while !stop_flag.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
    }

    drop(stream);
    Ok(())
}

fn build_audio_stream(
    app: tauri::AppHandle,
    device_id: String,
    device: Device,
    config: cpal::SupportedStreamConfig,
    audio_sender: mpsc::Sender<Vec<f32>>,
) -> Result<Stream, String> {
    let stream_config = config.clone().into();
    let error_callback = |error| eprintln!("audio stream error: {error}");

    match config.sample_format() {
        SampleFormat::F32 => build_input_stream::<f32>(
            app,
            device_id,
            device,
            stream_config,
            audio_sender,
            error_callback,
        ),
        SampleFormat::I16 => build_input_stream::<i16>(
            app,
            device_id,
            device,
            stream_config,
            audio_sender,
            error_callback,
        ),
        SampleFormat::U16 => build_input_stream::<u16>(
            app,
            device_id,
            device,
            stream_config,
            audio_sender,
            error_callback,
        ),
        sample_format => Err(format!("unsupported sample format: {sample_format:?}")),
    }
}

fn build_input_stream<T>(
    app: tauri::AppHandle,
    device_id: String,
    device: Device,
    config: cpal::StreamConfig,
    audio_sender: mpsc::Sender<Vec<f32>>,
    error_callback: impl FnMut(cpal::StreamError) + Send + 'static,
) -> Result<Stream, String>
where
    T: Sample + SizedSample + Send + 'static,
    f32: cpal::FromSample<T>,
{
    let mut frame_count = 0usize;
    let mut sum_squares = 0f32;
    let mut peak = 0f32;
    let channels = config.channels.max(1) as usize;

    device
        .build_input_stream(
            &config,
            move |data: &[T], _| {
                let mut mono_samples = Vec::with_capacity(data.len() / channels + 1);

                for frame in data.chunks(channels) {
                    let mut mixed = 0f32;

                    for sample in frame {
                        mixed += f32::from_sample(*sample);
                    }

                    let value = mixed / frame.len() as f32;
                    mono_samples.push(value);
                    sum_squares += value * value;
                    peak = peak.max(value.abs());
                    frame_count += 1;
                }

                let _ = audio_sender.send(mono_samples);

                if frame_count >= config.sample_rate.0 as usize / 10 {
                    let rms = (sum_squares / frame_count as f32).sqrt();
                    let level = (rms * 5.0).clamp(0.0, 1.0);
                    let clipping = peak > 0.95;

                    let _ = app.emit_to(
                        "main",
                        "audio-level",
                        AudioLevelPayload {
                            device_id: device_id.clone(),
                            level,
                            clipping,
                        },
                    );

                    frame_count = 0;
                    sum_squares = 0.0;
                    peak = 0.0;
                }
            },
            error_callback,
            None,
        )
        .map_err(|error| format!("cannot build audio input stream: {error}"))
}

fn run_input_diagnostics_loop(
    app: tauri::AppHandle,
    devices: Vec<(AudioDeviceInfo, Device)>,
    stop_flag: Arc<AtomicBool>,
) {
    let mut streams = Vec::new();

    for (info, device) in devices {
        let config = match device.default_input_config() {
            Ok(config) => config,
            Err(error) => {
                debug_log(format!(
                    "diagnostics: cannot read input config for {}: {error}",
                    info.name
                ));
                continue;
            }
        };

        let stream = match build_diagnostic_stream(app.clone(), info.id.clone(), device, config) {
            Ok(stream) => stream,
            Err(error) => {
                debug_log(format!(
                    "diagnostics: cannot build stream for {}: {error}",
                    info.name
                ));
                continue;
            }
        };

        if let Err(error) = stream.play() {
            debug_log(format!(
                "diagnostics: cannot start stream for {}: {error}",
                info.name
            ));
            continue;
        }

        debug_log(format!("diagnostics: listening to {}", info.name));
        streams.push(stream);
    }

    while !stop_flag.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
    }

    drop(streams);
    debug_log("diagnostics: stopped");
}

fn build_diagnostic_stream(
    app: tauri::AppHandle,
    device_id: String,
    device: Device,
    config: cpal::SupportedStreamConfig,
) -> Result<Stream, String> {
    let stream_config = config.clone().into();
    let error_callback = |error| eprintln!("diagnostic audio stream error: {error}");

    match config.sample_format() {
        SampleFormat::F32 => build_diagnostic_input_stream::<f32>(
            app,
            device_id,
            device,
            stream_config,
            error_callback,
        ),
        SampleFormat::I16 => build_diagnostic_input_stream::<i16>(
            app,
            device_id,
            device,
            stream_config,
            error_callback,
        ),
        SampleFormat::U16 => build_diagnostic_input_stream::<u16>(
            app,
            device_id,
            device,
            stream_config,
            error_callback,
        ),
        sample_format => Err(format!("unsupported sample format: {sample_format:?}")),
    }
}

fn build_diagnostic_input_stream<T>(
    app: tauri::AppHandle,
    device_id: String,
    device: Device,
    config: cpal::StreamConfig,
    error_callback: impl FnMut(cpal::StreamError) + Send + 'static,
) -> Result<Stream, String>
where
    T: Sample + SizedSample + Send + 'static,
    f32: cpal::FromSample<T>,
{
    let mut frame_count = 0usize;
    let mut sum_squares = 0f32;
    let mut peak = 0f32;
    let channels = config.channels.max(1) as usize;

    device
        .build_input_stream(
            &config,
            move |data: &[T], _| {
                for frame in data.chunks(channels) {
                    let mut mixed = 0f32;

                    for sample in frame {
                        mixed += f32::from_sample(*sample);
                    }

                    let value = mixed / frame.len() as f32;
                    sum_squares += value * value;
                    peak = peak.max(value.abs());
                    frame_count += 1;
                }

                if frame_count >= config.sample_rate.0 as usize / 10 {
                    let rms = (sum_squares / frame_count as f32).sqrt();
                    let level = (rms * 5.0).clamp(0.0, 1.0);
                    let clipping = peak > 0.95;

                    let _ = app.emit_to(
                        "main",
                        "diagnostic-audio-level",
                        AudioLevelPayload {
                            device_id: device_id.clone(),
                            level,
                            clipping,
                        },
                    );

                    frame_count = 0;
                    sum_squares = 0.0;
                    peak = 0.0;
                }
            },
            error_callback,
            None,
        )
        .map_err(|error| format!("cannot build diagnostic input stream: {error}"))
}

fn run_asr_loop(
    app: tauri::AppHandle,
    audio_receiver: mpsc::Receiver<Vec<f32>>,
    input_sample_rate: u32,
    backend: AsrBackendKind,
    stop_flag: Arc<AtomicBool>,
) {
    let mut resampler = AudioResampler::new(input_sample_rate);

    match backend {
        AsrBackendKind::SherpaOnnx => {
            run_sherpa_loop(app, audio_receiver, &mut resampler, stop_flag);
        }
        AsrBackendKind::Vosk => {
            run_vosk_loop(app, audio_receiver, &mut resampler, stop_flag);
        }
    }
}

fn run_sherpa_loop(
    app: tauri::AppHandle,
    audio_receiver: mpsc::Receiver<Vec<f32>>,
    resampler: &mut AudioResampler,
    stop_flag: Arc<AtomicBool>,
) {
    let Some(model_files) = find_sherpa_model_files() else {
        emit_final(&app, "Missing sherpa-onnx model under models/asr.");
        return;
    };

    let Some(recognizer) = create_sherpa_recognizer(model_files) else {
        emit_final(&app, "Failed to load sherpa-onnx model files.");
        return;
    };

    let stream = recognizer.create_stream();
    let mut last_partial = String::new();
    let mut chunks_seen = 0usize;
    let mut input_seen = 0usize;
    let mut output_seen = 0usize;

    emit_debug(&app, "sherpa-onnx ASR thread started");
    while !stop_flag.load(Ordering::Relaxed) {
        let Ok(samples) = audio_receiver.recv_timeout(Duration::from_millis(100)) else {
            continue;
        };

        chunks_seen += 1;
        input_seen += samples.len();
        let samples_16k = resampler.process(samples);
        output_seen += samples_16k.len();
        if chunks_seen % 50 == 0 {
            emit_debug(
                &app,
                &format!("sherpa audio stats: chunks={chunks_seen}, input={input_seen}, output16k={output_seen}"),
            );
        }
        if samples_16k.is_empty() {
            continue;
        }

        stream.accept_waveform(16_000, &samples_16k);

        while recognizer.is_ready(&stream) {
            recognizer.decode(&stream);
        }

        if let Some(result) = recognizer.get_result(&stream) {
            let text = result.text.trim().to_string();

            if !text.is_empty() && text != last_partial {
                last_partial = text.clone();
                emit_debug(&app, &format!("sherpa partial/final: {text}"));
                emit_asr(&app, text, result.is_final);
            }

            if recognizer.is_endpoint(&stream) {
                if !last_partial.is_empty() {
                    emit_asr(&app, last_partial.clone(), true);
                }
                recognizer.reset(&stream);
                last_partial.clear();
            }
        }
    }

    stream.input_finished();
}

fn run_vosk_loop(
    app: tauri::AppHandle,
    audio_receiver: mpsc::Receiver<Vec<f32>>,
    resampler: &mut AudioResampler,
    stop_flag: Arc<AtomicBool>,
) {
    let Some(runtime_dir) = find_vosk_runtime_dir() else {
        emit_final(&app, "Missing Vosk runtime DLLs under models/vosk/lib.");
        return;
    };

    add_path_dir(&runtime_dir);

    let Some(model_dir) = find_vosk_model_dir() else {
        emit_final(&app, "Missing Vosk model under models/vosk/model.");
        return;
    };

    let runtime = match VoskRuntime::load(runtime_dir.join("libvosk.dll")) {
        Ok(runtime) => runtime,
        Err(error) => {
            emit_final(&app, &format!("Failed to load Vosk runtime: {error}"));
            return;
        }
    };

    let Some(model) = runtime.create_model(&path_to_string(&model_dir)) else {
        emit_final(&app, "Failed to load Vosk model directory.");
        return;
    };

    let Some(mut recognizer) = runtime.create_recognizer(&model, 16_000.0) else {
        emit_final(&app, "Failed to create Vosk recognizer.");
        return;
    };

    let mut last_partial = String::new();
    let mut chunks_seen = 0usize;
    let mut input_seen = 0usize;
    let mut output_seen = 0usize;

    emit_debug(&app, "Vosk ASR thread started");
    while !stop_flag.load(Ordering::Relaxed) {
        let Ok(samples) = audio_receiver.recv_timeout(Duration::from_millis(100)) else {
            continue;
        };

        chunks_seen += 1;
        input_seen += samples.len();
        let samples_16k = resampler.process(samples);
        output_seen += samples_16k.len();
        if chunks_seen % 50 == 0 {
            emit_debug(
                &app,
                &format!("Vosk audio stats: chunks={chunks_seen}, input={input_seen}, output16k={output_seen}"),
            );
        }
        if samples_16k.is_empty() {
            continue;
        }

        let samples_i16: Vec<i16> = samples_16k
            .into_iter()
            .map(|sample| (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)
            .collect();

        match recognizer.accept_waveform(&samples_i16) {
            Some(1) => {
                if let Some(text) = recognizer.result_text() {
                    emit_debug(&app, &format!("Vosk final: {text}"));
                    emit_asr(&app, text, true);
                }
                last_partial.clear();
            }
            Some(0) => {
                if let Some(text) = recognizer.partial_text() {
                    if !text.is_empty() && text != last_partial {
                        last_partial = text.clone();
                        emit_debug(&app, &format!("Vosk partial: {text}"));
                        emit_asr(&app, text, false);
                    }
                }
            }
            _ => {
                emit_final(&app, "Vosk decode failed.");
                return;
            }
        }
    }

    if let Some(text) = recognizer.final_text() {
        emit_asr(&app, text, true);
    }
}

fn add_path_dir(dir: &Path) {
    if let Some(path) = std::env::var_os("PATH") {
        let mut paths: Vec<PathBuf> = std::env::split_paths(&path).collect();
        if !paths.iter().any(|path| path == dir) {
            paths.insert(0, dir.to_path_buf());
            if let Ok(joined) = std::env::join_paths(paths) {
                std::env::set_var("PATH", joined);
            }
        }
    }
}

fn emit_asr(app: &tauri::AppHandle, text: String, is_final: bool) {
    if let Ok(mut snapshot) = app.state::<AsrState>().snapshot.lock() {
        snapshot.sequence = snapshot.sequence.saturating_add(1);
        if is_final {
            if !snapshot.final_text.is_empty() {
                snapshot.final_text.push('\n');
            }
            snapshot.final_text.push_str(&text);
            snapshot.partial_text.clear();
        } else {
            snapshot.partial_text = text.clone();
        }
    }

    let _ = app.emit_to("main", "asr-result", AsrResultPayload { text, is_final });
}

fn emit_debug(app: &tauri::AppHandle, message: &str) {
    eprintln!("{message}");
    if let Ok(mut snapshot) = app.state::<AsrState>().snapshot.lock() {
        snapshot.sequence = snapshot.sequence.saturating_add(1);
        snapshot.debug_messages.push(message.to_string());
        if snapshot.debug_messages.len() > 8 {
            let excess = snapshot.debug_messages.len() - 8;
            snapshot.debug_messages.drain(..excess);
        }
    }

    let _ = app.emit_to(
        "main",
        "asr-debug",
        AsrDebugPayload {
            message: message.to_string(),
        },
    );
}

fn emit_final(app: &tauri::AppHandle, text: &str) {
    emit_asr(app, text.to_string(), true);
}

fn create_sherpa_recognizer(model_files: SherpaModelFiles) -> Option<OnlineRecognizer> {
    let mut config = OnlineRecognizerConfig::default();

    config.model_config.transducer.encoder = Some(path_to_string(&model_files.encoder));
    config.model_config.transducer.decoder = Some(path_to_string(&model_files.decoder));
    config.model_config.transducer.joiner = Some(path_to_string(&model_files.joiner));
    config.model_config.tokens = Some(path_to_string(&model_files.tokens));
    config.model_config.num_threads = 2;
    config.model_config.provider = Some("cpu".to_string());
    config.decoding_method = Some("greedy_search".to_string());
    config.enable_endpoint = true;
    config.rule1_min_trailing_silence = 1.2;
    config.rule2_min_trailing_silence = 0.8;
    config.rule3_min_utterance_length = 20.0;

    OnlineRecognizer::create(&config)
}

fn find_sherpa_model_files() -> Option<SherpaModelFiles> {
    let model_root = models_dir().join("asr");

    if !model_root.exists() {
        return None;
    }

    let mut stack = vec![model_root];

    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).ok()?;
        let mut encoder = None;
        let mut decoder = None;
        let mut joiner = None;
        let mut tokens = None;

        for entry in entries.flatten() {
            let path = entry.path();

            if path.is_dir() {
                stack.push(path);
                continue;
            }

            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };

            let name = name.to_ascii_lowercase();

            if name == "tokens.txt" {
                tokens = Some(path.clone());
            } else if name.starts_with("encoder") && name.ends_with(".onnx") {
                if encoder.is_none() || name.contains(".int8.") {
                    encoder = Some(path.clone());
                }
            } else if name.starts_with("decoder") && name.ends_with(".onnx") {
                if decoder.is_none() || name.contains(".int8.") {
                    decoder = Some(path.clone());
                }
            } else if name.starts_with("joiner") && name.ends_with(".onnx") {
                if joiner.is_none() || name.contains(".int8.") {
                    joiner = Some(path.clone());
                }
            }
        }

        if let (Some(encoder), Some(decoder), Some(joiner), Some(tokens)) =
            (encoder, decoder, joiner, tokens)
        {
            return Some(SherpaModelFiles {
                encoder,
                decoder,
                joiner,
                tokens,
            });
        }
    }

    None
}

fn find_vosk_model_dir() -> Option<PathBuf> {
    let model_root = models_dir().join("vosk").join("model");

    if is_vosk_model_dir(&model_root) {
        return Some(model_root);
    }

    for entry in std::fs::read_dir(&model_root).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() && is_vosk_model_dir(&path) {
            return Some(path);
        }
    }

    None
}

fn is_vosk_model_dir(path: &Path) -> bool {
    path.join("am").exists() && path.join("conf").exists() && path.join("ivector").exists()
}

fn find_vosk_runtime_dir() -> Option<PathBuf> {
    let runtime_root = models_dir().join("vosk").join("lib");
    let dll = runtime_root.join("libvosk.dll");

    dll.exists().then_some(runtime_root)
}

fn models_dir() -> PathBuf {
    let cwd_models = Path::new("models");
    if cwd_models.exists() {
        return cwd_models.to_path_buf();
    }

    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors() {
            let candidate = ancestor.join("models");
            if candidate.exists() {
                return candidate;
            }

            let project_candidate = ancestor.join("..").join("..").join("models");
            if project_candidate.exists() {
                return project_candidate;
            }
        }
    }

    PathBuf::from("../models")
}

impl AudioResampler {
    fn new(input_sample_rate: u32) -> Self {
        let inner = if input_sample_rate == 16_000 {
            None
        } else {
            FftFixedInOut::<f32>::new(input_sample_rate as usize, 16_000, 1024, 1).ok()
        };
        let input_frames_next = inner
            .as_ref()
            .map(|resampler| resampler.input_frames_next())
            .unwrap_or(0);

        Self {
            input_sample_rate,
            inner,
            input_buffer: Vec::new(),
            input_frames_next,
        }
    }

    fn process(&mut self, samples: Vec<f32>) -> Vec<f32> {
        if self.input_sample_rate == 16_000 {
            return samples;
        }

        let Some(resampler) = self.inner.as_mut() else {
            return Vec::new();
        };

        self.input_buffer.extend(samples);
        let mut output = Vec::new();

        while self.input_buffer.len() >= self.input_frames_next {
            let chunk: Vec<f32> = self.input_buffer.drain(..self.input_frames_next).collect();

            match resampler.process(&[chunk], None) {
                Ok(mut channels) => {
                    if let Some(mut channel) = channels.pop() {
                        output.append(&mut channel);
                    }
                    self.input_frames_next = resampler.input_frames_next();
                }
                Err(error) => {
                    eprintln!("resample failed: {error}");
                    self.input_buffer.clear();
                    break;
                }
            }
        }

        output
    }
}

fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AudioMonitorState::default())
        .manage(AudioDiagnosticsState::default())
        .manage(AsrState::default())
        .invoke_handler(tauri::generate_handler![
            list_audio_devices,
            list_asr_backends,
            list_displays,
            check_asr_model,
            close_caption_window,
            frontend_debug,
            get_asr_snapshot,
            import_script_file,
            show_caption_window,
            start_input_diagnostics,
            start_audio_monitor,
            stop_input_diagnostics,
            stop_audio_monitor
        ])
        .on_page_load(|webview, payload| {
            debug_log(format!(
                "page_load label={} event={:?} url={}",
                webview.label(),
                payload.event(),
                payload.url()
            ));
        })
        .setup(|app| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_title("Prompter");
                attach_main_window_shutdown(app.handle().clone(), window);
            }
            if let Some(window) = app.get_webview_window("caption") {
                debug_log("caption window found during setup");
                attach_caption_window_debug(app.handle().clone(), window);
            } else {
                debug_log("caption window missing during setup");
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_text_script_with_summary() {
        let path = std::env::temp_dir().join(format!(
            "prompter-import-test-{}.txt",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, "第一行\n\n第二行\n").unwrap();

        let imported = import_text_script(&path, "sample.txt", "txt").unwrap();

        assert_eq!(imported.source_type, "txt");
        assert_eq!(imported.source_name, "sample.txt");
        assert_eq!(imported.text, "第一行\n\n第二行\n");
        assert!(imported.summary.contains("2"));

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn extracts_pptx_note_text_runs() {
        let xml = r#"
            <p:notes>
              <a:t>第一段备注</a:t>
              <a:t>第二段备注</a:t>
            </p:notes>
        "#;

        assert_eq!(extract_pptx_xml_text(xml), "第一段备注\n第二段备注");
        assert_eq!(
            pptx_slide_number("ppt/notesSlides/notesSlide12.xml"),
            Some(12)
        );
    }

    #[test]
    fn extracts_docx_document_paragraphs() {
        let xml = r#"
            <w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
              <w:body>
                <w:p><w:r><w:t>第一段正文</w:t></w:r></w:p>
                <w:p>
                  <w:r><w:t>第二段</w:t></w:r>
                  <w:r><w:tab/></w:r>
                  <w:r><w:t>正文</w:t></w:r>
                  <w:r><w:br/></w:r>
                  <w:r><w:t>换行</w:t></w:r>
                </w:p>
              </w:body>
            </w:document>
        "#;

        assert_eq!(extract_docx_xml_text(xml), "第一段正文\n第二段\t正文\n换行");
    }

    #[test]
    #[ignore = "requires local ASR model files under models/"]
    fn detects_local_asr_models() {
        assert!(
            find_sherpa_model_files().is_some(),
            "sherpa-onnx model should be detected under models/asr"
        );
        assert!(
            find_vosk_model_dir().is_some(),
            "Vosk model should be detected under models/vosk/model"
        );
        assert!(
            find_vosk_runtime_dir().is_some(),
            "Vosk runtime should be detected under models/vosk/lib"
        );
    }
}
