//! Local WeRC service composition. UI, desktop authorization and update policy
//! belong to the host application that calls this module.
mod workers;

use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::{sync::watch, task::JoinHandle};
use werc_application::Application;
use werc_domain::{AppError, AppResult};
use werc_infrastructure::SqliteRepository;
use werc_wechat_win::managed_messages::ManagedWindowsWechatProvider;

pub use workers::WorkerEvent;

pub struct LocalHost {
    pub native_provider: Arc<ManagedWindowsWechatProvider>,
    pub application: Arc<Application>,
    pub repository: Arc<SqliteRepository>,
    server: Mutex<ServerState>,
    api_change: tokio::sync::Mutex<()>,
    jobs: Vec<JoinHandle<()>>,
    _instance_lock: std::fs::File,
}

#[derive(Default)]
struct ServerState {
    stopping: bool,
    listener: Option<ActiveServer>,
}

struct ActiveServer {
    address: String,
    shutdown: watch::Sender<bool>,
    released: watch::Receiver<()>,
}

impl LocalHost {
    pub fn api_address(&self) -> Result<Option<String>, AppError> {
        let server = self.server.lock().map_err(|_| AppError::internal())?;
        Ok(server
            .listener
            .as_ref()
            .filter(|listener| {
                !*listener.shutdown.borrow()
                    && listener.released.has_changed().is_ok()
                    && self.application.status().api_enabled
            })
            .map(|listener| listener.address.clone()))
    }

    fn stop_api(&self, stopping: bool) -> AppResult<Option<watch::Receiver<()>>> {
        let mut server = self.server.lock().map_err(|_| AppError::internal())?;
        server.stopping |= stopping;
        self.application.enable_api(false);
        Ok(server.listener.as_ref().map(|listener| {
            listener.shutdown.send_replace(true);
            listener.released.clone()
        }))
    }

    pub async fn configure_api(&self, enabled: bool, port: u16) -> AppResult<()> {
        let _work = self.application.begin_background_work()?;
        let _change = self.api_change.lock().await;
        if !enabled {
            if let Some(mut released) = self.stop_api(false)? {
                let _ = released.changed().await;
            }
            return Ok(());
        }
        if port < 1024 {
            return Err(AppError::new("INVALID_ARGUMENT", "端口需为 1024–65535"));
        }
        // A caller may have canceled a previous stop while the socket was closing.
        let closing = self
            .server
            .lock()
            .map_err(|_| AppError::internal())?
            .listener
            .as_ref()
            .filter(|listener| *listener.shutdown.borrow())
            .map(|listener| listener.released.clone());
        if let Some(mut released) = closing {
            let _ = released.changed().await;
        }
        let mut server = self.server.lock().map_err(|_| AppError::internal())?;
        if server.stopping {
            return Err(AppError::new("BUSY", "程序正在退出"));
        }
        if server
            .listener
            .as_ref()
            .is_some_and(|listener| listener.released.has_changed().is_ok())
        {
            return Err(AppError::new(
                "API_ALREADY_RUNNING",
                "请先停止 API 再更改端口",
            ));
        }
        let listener =
            std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).map_err(|_| {
                AppError::new("PORT_UNAVAILABLE", "端口无法监听；未终止占用端口的其他程序")
            })?;
        listener
            .set_nonblocking(true)
            .map_err(|_| AppError::internal())?;
        let listener =
            tokio::net::TcpListener::from_std(listener).map_err(|_| AppError::internal())?;
        let address = format!(
            "http://{}",
            listener.local_addr().map_err(|_| AppError::internal())?
        );
        let (shutdown, receiver) = watch::channel(false);
        let (released, socket_closed) = watch::channel(());
        server.listener = Some(ActiveServer {
            address,
            shutdown,
            released: socket_closed,
        });
        self.application.enable_api(true);
        let application = self.application.clone();
        tokio::spawn(async move {
            let _ = werc_http_api::serve(listener, application, receiver, released).await;
        });
        Ok(())
    }

    pub fn shutdown(&self) -> AppResult<()> {
        self.stop_api(true)?;
        for job in &self.jobs {
            job.abort();
        }
        self.native_provider.disconnect(None)
    }
}

impl LocalHost {
    pub fn open(
        instance_lock: std::fs::File,
        database: Option<&Path>,
        provider: ManagedWindowsWechatProvider,
        before_schema_commit: impl FnOnce() -> AppResult<()>,
    ) -> AppResult<Self> {
        let repository = Arc::new(match database {
            Some(path) => SqliteRepository::open_with_migration_marker(path, before_schema_commit)?,
            None => SqliteRepository::in_memory()?,
        });
        purge_media(&repository)?;
        let native_provider = Arc::new(provider);
        let application = Arc::new(Application::new(
            repository.clone(),
            native_provider.clone(),
        ));
        application.recover_local_tasks()?;
        application.recover_sends_local()?;
        Ok(Self {
            native_provider,
            application,
            repository,
            server: Mutex::default(),
            api_change: tokio::sync::Mutex::default(),
            jobs: Vec::new(),
            _instance_lock: instance_lock,
        })
    }

    pub fn start_workers(
        &mut self,
        runtime: &tokio::runtime::Handle,
        events: impl Fn(WorkerEvent<'_>) + Send + Sync + 'static,
    ) {
        if self.jobs.is_empty() {
            self.jobs = workers::start(self, runtime, Arc::new(events));
        }
    }
}

impl Drop for LocalHost {
    fn drop(&mut self) {
        let _ = self.stop_api(true);
        for job in &self.jobs {
            job.abort();
        }
    }
}

fn purge_media(repository: &SqliteRepository) -> AppResult<()> {
    repository.purge_expired_audio()?;
    repository.purge_expired_images()?;
    repository.purge_expired_files()?;
    repository.purge_expired_videos().map(|_| ())
}

pub fn lock_profile(directory: &Path) -> Result<std::fs::File, AppError> {
    let open_error = |_| AppError::new("PROFILE_UNAVAILABLE", "无法打开资料目录");
    std::fs::create_dir_all(directory).map_err(open_error)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join("instance.lock"))
        .map_err(open_error)?;
    lock.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => AppError::new(
            "INSTANCE_ALREADY_RUNNING",
            "此配置已有程序运行，请从托盘打开",
        ),
        std::fs::TryLockError::Error(_) => AppError::new("PROFILE_UNAVAILABLE", "无法锁定资料目录"),
    })?;
    Ok(lock)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn stopping_releases_the_port_and_ends_the_previous_event_stream() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let profile =
            std::env::temp_dir().join(format!("werc-listener-{}-{stamp}", std::process::id()));
        let host = LocalHost::open(
            lock_profile(&profile).unwrap(),
            None,
            ManagedWindowsWechatProvider::default(),
            || Ok(()),
        )
        .unwrap();
        let account = host
            .application
            .register_account_local("listener test")
            .unwrap();
        let token = host
            .application
            .issue_token_with_validity_local(
                "listener test",
                vec![account.id.clone()],
                vec!["events:read".into()],
                werc_application::TokenValidity::Permanent,
            )
            .unwrap();
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = probe.local_addr().unwrap();
        drop(probe);

        host.configure_api(true, address.port()).await.unwrap();
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let request = format!(
            "GET /api/v1/events/stream?account_id={} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
            account.id, address, token.secret
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !response.windows(4).any(|w| w == b"\r\n\r\n") {
                assert_ne!(stream.read_buf(&mut response).await.unwrap(), 0);
            }
        })
        .await
        .unwrap();
        assert!(response.starts_with(b"HTTP/1.1 200"));

        host.configure_api(false, address.port()).await.unwrap();
        assert!(host.api_address().unwrap().is_none());
        host.configure_api(true, address.port()).await.unwrap();
        assert_eq!(
            host.api_address().unwrap(),
            Some(format!("http://{address}"))
        );
        tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut response))
            .await
            .unwrap()
            .unwrap();
        let response = String::from_utf8(response).unwrap();
        assert!(response.contains("event: stream.closed"));
        assert!(response.contains("API_PAUSED"));

        host.configure_api(false, address.port()).await.unwrap();
        drop(host);
        std::fs::remove_file(profile.join("instance.lock")).unwrap();
        std::fs::remove_dir(profile).unwrap();
    }
}
