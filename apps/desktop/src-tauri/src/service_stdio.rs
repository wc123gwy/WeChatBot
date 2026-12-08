//! Lifecycle protocol for the process that launched the official desktop host.
use super::*;
use std::{
    ffi::OsString,
    io::{self, BufRead, Write},
    path::PathBuf,
};

pub(super) struct Profile {
    pub webview_directory: PathBuf,
}

pub(super) fn requested(args: &[OsString]) -> bool {
    args.iter().any(|arg| arg == "--service-stdio")
}

pub(super) fn directory(args: &[OsString]) -> Result<PathBuf, &'static str> {
    if args.iter().filter(|arg| *arg == "--service-stdio").count() != 1 {
        return Err("INVALID_SERVICE_ARGUMENTS");
    }
    profile_directory::selected(args.iter().cloned())
        .ok()
        .flatten()
        .ok_or("SERVICE_DATA_DIRECTORY_REQUIRED")
}

#[cfg(windows)]
fn is_pipe(standard_handle: u32) -> bool {
    use windows_sys::Win32::{
        Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType},
        System::Console::GetStdHandle,
    };
    unsafe { GetFileType(GetStdHandle(standard_handle)) == FILE_TYPE_PIPE }
}

#[cfg(windows)]
pub(super) fn pipes_available() -> bool {
    use windows_sys::Win32::System::Console::{STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    is_pipe(STD_INPUT_HANDLE) && is_pipe(STD_OUTPUT_HANDLE)
}

#[cfg(not(windows))]
pub(super) fn pipes_available() -> bool {
    false
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Status {
    Starting,
    WaitingForUnlock,
    WaitingForApi,
    Ready { api_address: String },
    Failed { code: &'static str },
    Error { code: &'static str },
    Stopping,
}

#[derive(Serialize)]
struct Reply {
    protocol: u32,
    version: &'static str,
    #[serde(flatten)]
    status: Status,
}

fn write_status(out: &mut impl Write, status: Status) -> io::Result<()> {
    serde_json::to_writer(
        &mut *out,
        &Reply {
            protocol: 1,
            version: env!("CARGO_PKG_VERSION"),
            status,
        },
    )?;
    out.write_all(b"\n")?;
    out.flush()
}

pub(super) fn startup_error(code: &'static str) {
    let _ = write_status(&mut io::stdout().lock(), Status::Failed { code });
}

fn listener_status(api_address: Option<String>, locked: bool) -> Status {
    match api_address {
        Some(api_address) => Status::Ready { api_address },
        None if locked => Status::WaitingForUnlock,
        None => Status::WaitingForApi,
    }
}

fn status(app: &tauri::AppHandle) -> Result<Status, AppError> {
    match app.state::<startup::Startup>().snapshot()?.phase.as_str() {
        "failed" => Ok(Status::Failed {
            code: "STARTUP_FAILED",
        }),
        "ready" => {
            let desktop = app.state::<DesktopState>();
            let address = desktop.api_address()?;
            // The desktop lock does not revoke already-authorized HTTP clients.
            let locked = address.is_none()
                && match app.state::<app_lock::AppLock>().require_open() {
                    Ok(()) => false,
                    Err(e) if matches!(e.code.as_str(), "APP_LOCKED" | "LOCK_BUSY") => true,
                    Err(e) => return Err(e),
                };
            Ok(listener_status(address, locked))
        }
        _ => Ok(Status::Starting),
    }
}

pub(super) fn start(app: tauri::AppHandle) -> io::Result<()> {
    std::thread::Builder::new()
        .name("werc-service-stdio".into())
        .spawn(move || {
            let mut out = io::stdout().lock();
            for line in io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                let command = line.trim();
                let reply = match command {
                    "status" => status(&app).unwrap_or(Status::Error {
                        code: "STATUS_UNAVAILABLE",
                    }),
                    "show" => {
                        show_main_window(&app);
                        status(&app).unwrap_or(Status::Error {
                            code: "STATUS_UNAVAILABLE",
                        })
                    }
                    "stop" => Status::Stopping,
                    _ => Status::Error {
                        code: "UNKNOWN_COMMAND",
                    },
                };
                if write_status(&mut out, reply).is_err() || command == "stop" {
                    break;
                }
            }
            // EOF also requests shutdown. Let any active startup migration finish
            // before releasing the profile lock.
            app.state::<startup::Startup>().wait_for_finish();
            if let Some(desktop) = app.try_state::<DesktopState>() {
                if let Err(error) = desktop.shutdown() {
                    diagnostics::record(&app, "lifecycle", &error);
                    app.exit(1);
                    return;
                }
            }
            app.exit(0);
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_requires_one_flag_and_an_explicit_profile() {
        let parse = |args: &[&str]| directory(&args.iter().map(OsString::from).collect::<Vec<_>>());
        assert!(parse(&["--service-stdio"]).is_err());
        assert!(parse(&["--service-stdio", "--data-directory", "--service-stdio"]).is_err());
        assert_eq!(
            parse(&["--service-stdio", "--data-directory", "Bot Profile"]).unwrap(),
            std::env::current_dir().unwrap().join("Bot Profile")
        );
    }

    #[test]
    fn ready_requires_a_listener_and_only_reports_lifecycle_metadata() {
        assert_eq!(listener_status(None, false), Status::WaitingForApi);
        assert_eq!(listener_status(None, true), Status::WaitingForUnlock);
        let address = "http://127.0.0.1:5031";
        let mut response = Vec::new();
        write_status(&mut response, listener_status(Some(address.into()), true)).unwrap();
        assert_eq!(response.last(), Some(&b'\n'));
        let reply: serde_json::Value = serde_json::from_slice(&response).unwrap();
        assert_eq!(
            reply,
            serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "protocol": 1,
                "state": "ready",
                "api_address": address,
            })
        );
    }
}
