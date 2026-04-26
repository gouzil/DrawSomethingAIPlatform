use serde::Serialize;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::api::process::{Command, CommandChild, CommandEvent};
use tauri::{AppHandle, Manager, State};

const LOCAL_VL_MODEL_NAME: &str = "Qwen3VL-2B-Instruct-GGUF";
const LOCAL_VL_API_KEY: &str = "local";
const LOCAL_VL_HOST: &str = "127.0.0.1";
const LOCAL_VL_PREFERRED_PORT: u16 = 8080;

#[derive(Clone, Default)]
pub struct LocalVlState {
    pub child: Arc<Mutex<Option<CommandChild>>>,
    pub port: Arc<Mutex<Option<u16>>>,
}

#[derive(Serialize)]
pub struct LocalVlModelStatus {
    success: bool,
    loaded: bool,
    url: Option<String>,
    port: Option<u16>,
    model: String,
    api_key: String,
    message: String,
}

fn api_url(port: u16) -> String {
    format!("http://{}:{}/v1", LOCAL_VL_HOST, port)
}

fn status(
    success: bool,
    loaded: bool,
    port: Option<u16>,
    message: impl Into<String>,
) -> LocalVlModelStatus {
    LocalVlModelStatus {
        success,
        loaded,
        url: port.map(api_url),
        port,
        model: LOCAL_VL_MODEL_NAME.to_string(),
        api_key: LOCAL_VL_API_KEY.to_string(),
        message: message.into(),
    }
}

fn find_available_port() -> Option<u16> {
    for port in LOCAL_VL_PREFERRED_PORT..LOCAL_VL_PREFERRED_PORT.saturating_add(200) {
        if TcpListener::bind((LOCAL_VL_HOST, port)).is_ok() {
            return Some(port);
        }
    }
    None
}

fn resolve_cpp_model_services_dir(app: &AppHandle) -> Result<PathBuf, String> {
    if let Some(path) = app.path_resolver().resolve_resource("cpp_model_services") {
        if path.exists() {
            return Ok(path);
        }
    }

    let mut candidates = Vec::new();
    if let Ok(current_dir) = std::env::current_dir() {
        candidates.push(current_dir.join("cpp_model_services"));
        candidates.push(current_dir.join("../cpp_model_services"));
        candidates.push(current_dir.join("../../cpp_model_services"));
    }

    if let Ok(exe_path) = std::env::current_exe() {
        let mut current = exe_path.parent();
        while let Some(dir) = current {
            candidates.push(dir.join("cpp_model_services"));
            current = dir.parent();
        }
    }

    for candidate in candidates {
        if candidate.exists() {
            return Ok(candidate);
        }
    }

    Err("cpp_model_services resource was not found. Run the Tauri build script so llama.cpp resources are bundled.".to_string())
}

fn resolve_qwen3vl_paths(app: &AppHandle) -> Result<(PathBuf, PathBuf), String> {
    let service_dir = resolve_cpp_model_services_dir(app)?;
    let model_dir = service_dir.join("models").join("Qwen3VL-2B-Instruct");
    let model_path = model_dir.join("Qwen3VL-2B-Instruct-Q8_0.gguf");
    let mmproj_path = model_dir.join("mmproj-Qwen3VL-2B-Instruct-Q8_0.gguf");

    if !model_path.exists() || !mmproj_path.exists() {
        return Err(format!(
            "Qwen3-VL GGUF files are missing. Run `python cpp_model_services/prepare_model.py` before packaging. Expected model at `{}` and mmproj at `{}`.",
            model_path.display(),
            mmproj_path.display()
        ));
    }

    Ok((model_path, mmproj_path))
}

#[tauri::command]
pub fn get_local_vl_model_status(state: State<LocalVlState>) -> LocalVlModelStatus {
    let port = *state.port.lock().unwrap();
    let loaded = state.child.lock().unwrap().is_some() && port.is_some();
    status(
        true,
        loaded,
        port,
        if loaded {
            "Local VL model is running."
        } else {
            "Local VL model is stopped."
        },
    )
}

#[tauri::command]
pub fn start_local_vl_model(app: AppHandle, state: State<LocalVlState>) -> LocalVlModelStatus {
    if state.child.lock().unwrap().is_some() {
        let port = *state.port.lock().unwrap();
        return status(
            true,
            port.is_some(),
            port,
            "Local VL model is already running.",
        );
    }

    let (model_path, mmproj_path) = match resolve_qwen3vl_paths(&app) {
        Ok(paths) => paths,
        Err(message) => return status(false, false, None, message),
    };

    let port = match find_available_port() {
        Some(port) => port,
        None => {
            return status(
                false,
                false,
                None,
                "No available local port was found for llama-server.",
            )
        }
    };

    let args = vec![
        "--model".to_string(),
        model_path.to_string_lossy().to_string(),
        "--mmproj".to_string(),
        mmproj_path.to_string_lossy().to_string(),
        "--host".to_string(),
        LOCAL_VL_HOST.to_string(),
        "--port".to_string(),
        port.to_string(),
        "--ctx-size".to_string(),
        "4096".to_string(),
        "--threads".to_string(),
        "4".to_string(),
    ];

    let command = match Command::new_sidecar("llama-server") {
        Ok(command) => command,
        Err(error) => {
            return status(
                false,
                false,
                None,
                format!("Failed to create llama-server sidecar command: {}", error),
            )
        }
    };

    match command.args(args).spawn() {
        Ok((mut rx, child)) => {
            *state.child.lock().unwrap() = Some(child);
            *state.port.lock().unwrap() = Some(port);

            let child_state = state.child.clone();
            let port_state = state.port.clone();
            tauri::async_runtime::spawn(async move {
                while let Some(event) = rx.recv().await {
                    match event {
                        CommandEvent::Stdout(line) => println!("[local-vl] {}", line),
                        CommandEvent::Stderr(line) => eprintln!("[local-vl] {}", line),
                        CommandEvent::Error(error) => {
                            eprintln!("[local-vl] process error: {}", error)
                        }
                        CommandEvent::Terminated(payload) => {
                            println!("[local-vl] process terminated: {:?}", payload.code);
                            break;
                        }
                        _ => {}
                    }
                }
                *child_state.lock().unwrap() = None;
                *port_state.lock().unwrap() = None;
            });

            status(
                true,
                true,
                Some(port),
                "Local VL model is starting. Test the connection after llama-server finishes loading the model.",
            )
        }
        Err(error) => status(
            false,
            false,
            None,
            format!("Failed to start llama-server: {}", error),
        ),
    }
}

pub fn stop_local_vl_model_state(state: &LocalVlState) {
    if let Some(mut child) = state.child.lock().unwrap().take() {
        let _ = child.kill();
    }
    *state.port.lock().unwrap() = None;
}

#[tauri::command]
pub fn stop_local_vl_model(state: State<LocalVlState>) -> LocalVlModelStatus {
    stop_local_vl_model_state(state.inner());
    status(true, false, None, "Local VL model stopped.")
}
