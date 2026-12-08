//! Local WeRC service composition. UI, desktop authorization and update policy
//! belong to the host application that calls this module.
mod workers;

use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::task::JoinHandle;
use werc_application::Application;
use werc_domain::{AppError, AppResult};
use werc_infrastructure::SqliteRepository;
use werc_wechat_win::managed_messages::ManagedWindowsWechatProvider;

pub use workers::WorkerEvent;

pub struct LocalHost {
    pub native_provider: Arc<ManagedWindowsWechatProvider>,
    pub application: Arc<Application>,
    pub repository: Arc<SqliteRepository>,
    server: Arc<Mutex<ServerState>>,
    jobs: Vec<JoinHandle<()>>,
    _instance_lock: std::fs::File,
}

#[derive(Default)]
struct ServerState {
    stopping: bool,
    address: Option<String>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
}
impl LocalHost {
    pub fn api_address(&self) -> Result<Option<String>, AppError> {
        let server = self.server.lock().map_err(|_| AppError::internal())?;
        Ok(server
            .shutdown
            .as_ref()
            .filter(|shutdown| !shutdown.is_closed() && self.application.status().api_enabled)
            .and(server.address.clone()))
    }

    fn stop_api(&self, stopping: bool) -> Result<(), AppError> {
        let mut server = self.server.lock().map_err(|_| AppError::internal())?;
        server.stopping |= stopping;
        self.application.enable_api(false);
        if let Some(shutdown) = server.shutdown.take() {
            let _ = shutdown.send(());
        }
        server.address = None;
        Ok(())
    }

    pub async fn configure_api(&self, enabled: bool, port: u16) -> AppResult<()> {
        let _work = self.application.begin_background_work()?;
        if !enabled {
            return self.stop_api(false);
        }
        if port < 1024 {
            return Err(AppError::new("INVALID_ARGUMENT", "端口需为 1024–65535"));
        }
        let (listener, receiver) = {
            let mut server = self.server.lock().map_err(|_| AppError::internal())?;
            if server.stopping {
                return Err(AppError::new("BUSY", "程序正在退出"));
            }
            if server
                .shutdown
                .as_ref()
                .is_some_and(|sender| !sender.is_closed())
            {
                return Err(AppError::new(
                    "API_ALREADY_RUNNING",
                    "请先停止 API 再更改端口",
                ));
            }
            let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
                .map_err(|_| {
                    AppError::new("PORT_UNAVAILABLE", "端口无法监听；未终止占用端口的其他程序")
                })?;
            listener
                .set_nonblocking(true)
                .map_err(|_| AppError::internal())?;
            let listener =
                tokio::net::TcpListener::from_std(listener).map_err(|_| AppError::internal())?;
            let (shutdown, receiver) = tokio::sync::oneshot::channel();
            server.address = Some(format!(
                "http://{}",
                listener.local_addr().map_err(|_| AppError::internal())?
            ));
            server.shutdown = Some(shutdown);
            self.application.enable_api(true);
            (listener, receiver)
        };
        let application = self.application.clone();
        let server = self.server.clone();
        tokio::spawn(async move {
            let _ = werc_http_api::serve(listener, application.clone(), receiver).await;
            if let Ok(mut server) = server.lock()
                && server
                    .shutdown
                    .as_ref()
                    .is_some_and(|sender| sender.is_closed())
            {
                application.enable_api(false);
                server.shutdown = None;
                server.address = None;
            }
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
            server: Arc::default(),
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
