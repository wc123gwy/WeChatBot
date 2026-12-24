use super::*;
use std::time::Duration;

pub enum WorkerEvent<'a> {
    Error(&'static str, &'a AppError),
    Received(&'a Application, &'a str),
    TaskCompleted(Duration),
    SendProcessed(Duration),
}

pub(super) fn start(
    host: &LocalHost,
    runtime: &tokio::runtime::Handle,
    events: Arc<impl Fn(WorkerEvent<'_>) + Send + Sync + 'static>,
) -> Vec<JoinHandle<()>> {
    let application = host.application.clone();
    let native_provider = host.native_provider.clone();
    let repository = host.repository.clone();
    let mut jobs = Vec::new();
    let recovery_application = application.clone();
    let recovery_events = events.clone();
    let recovery_provider = native_provider.clone();
    jobs.push(runtime.spawn(async move {
        loop {
            let worker = recovery_application.clone();
            let events = recovery_events.clone();
            let provider = recovery_provider.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let Ok(_work) = worker.begin_background_work() else {
                    return Ok(());
                };
                if let Some(account) = worker.current_connection_local()?.account_id {
                    if provider.status().is_ok_and(|status| {
                        status.connected && status.account_id.as_deref() == Some(account.as_str())
                    }) {
                        // Foreground reads take priority. BUSY is expected transient contention,
                        // so the automatic worker silently yields and tries again next cycle.
                        for result in [
                            worker.discover_backfill_sources_local(&account),
                            worker.step_backfill_local(&account).map(|_| ()),
                        ] {
                            if let Err(error) = result
                                && !matches!(error.code.as_str(), "NATIVE_NOT_CONNECTED" | "BUSY")
                            {
                                events(WorkerEvent::Error("backfill", &error));
                            }
                        }
                    }
                    if let Err(error) = worker.step_message_preservation_local(&account) {
                        events(WorkerEvent::Error("message-preservation", &error));
                    }
                    if let Err(error) = worker.step_moment_preservation_local(&account) {
                        events(WorkerEvent::Error("moment-preservation", &error));
                    }
                }
                Ok::<_, AppError>(())
            })
            .await;
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    }));
    let author_application = application.clone();
    jobs.push(runtime.spawn(async move {
        loop {
            let worker = author_application.clone();
            let result = tokio::task::spawn_blocking(move || {
                let Ok(_work) = worker.begin_background_work() else {
                    return Ok(false);
                };
                let Some(account) = worker.current_connection_local()?.account_id else {
                    return Ok(false);
                };
                worker.step_receive_author_local(&account)
            })
            .await;
            if !matches!(result, Ok(Ok(true))) {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
        }
    }));
    let voice_application = application.clone();
    let voice_events = events.clone();
    jobs.push(runtime.spawn(async move {
        loop {
            let worker = voice_application.clone();
            let events = voice_events.clone();
            let result = tokio::task::spawn_blocking(move || {
                let Ok(_work) = worker.begin_background_work() else {
                    return Ok(false);
                };
                let Some(account) = worker.current_connection_local()?.account_id else {
                    return Ok(false);
                };
                let result = worker.step_auto_voice_local(&account);
                if let Err(error) = &result {
                    events(WorkerEvent::Error("voice-cache", error));
                }
                result
            })
            .await;
            if !matches!(result, Ok(Ok(true))) {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
        }
    }));
    let receiver_application = application.clone();
    let receive_events = events.clone();
    jobs.push(runtime.spawn(async move {
        loop {
            let provider = native_provider.clone();
            let receiver = receiver_application.clone();
            let events = receive_events.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let Ok(_work) = receiver.begin_background_work() else {
                    return;
                };
                if let Ok(status) = provider.status()
                    && let Some(account) = status.account_id
                {
                    for _ in 0..16 {
                        match receiver.receive_once_local(&account) {
                            Ok(progress) => {
                                let _ = provider.receive_progressed(&account);
                                if progress.stored {
                                    events(WorkerEvent::Received(&receiver, &account));
                                }
                                if !progress.acknowledged {
                                    break;
                                }
                            }
                            Err(e) => {
                                events(WorkerEvent::Error("receive", &e));
                                let _ = provider.receive_failed(&account, &e.code);
                                break;
                            }
                        }
                    }
                }
            })
            .await;
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }));
    let task_events = events.clone();
    let task_application = application.clone();
    jobs.push(runtime.spawn(async move {
        let mut cycle = 0u32;
        loop {
            let worker = task_application.clone();
            let events = task_events.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let Ok(_work) = worker.begin_background_work() else {
                    return Ok(false);
                };
                let started = std::time::Instant::now();
                let result = worker.run_local_task_once();
                if matches!(result, Ok(true)) {
                    events(WorkerEvent::TaskCompleted(started.elapsed()));
                }
                if let Err(error) = &result {
                    events(WorkerEvent::Error("task", error));
                }
                result
            })
            .await;
            cycle = cycle.wrapping_add(1);
            if cycle.is_multiple_of(300) {
                let repository = repository.clone();
                let worker = task_application.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let Ok(_work) = worker.begin_background_work() else {
                        return Ok(());
                    };
                    purge_media(&repository)
                })
                .await;
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    }));
    let recent_receipt_application = application.clone();
    jobs.push(runtime.spawn(async move {
        loop {
            recent_receipt_application.wait_for_recent_receipt().await;
            let worker = recent_receipt_application.clone();
            let _ =
                tokio::task::spawn_blocking(move || worker.reconcile_recent_receipt_local()).await;
        }
    }));
    let receipt_application = application.clone();
    jobs.push(runtime.spawn(async move {
        let mut receipt_cursor: Option<(String, Option<i64>)> = None;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            let reconciler = receipt_application.clone();
            let cursor = receipt_cursor.clone();
            if let Ok(Ok(next)) = tokio::task::spawn_blocking(move || {
                let Some(account) = reconciler.current_connection_local()?.account_id else {
                    return Ok::<_, werc_domain::AppError>(None);
                };
                let before = cursor
                    .filter(|(a, _)| a == &account)
                    .and_then(|(_, position)| position);
                let progress = reconciler.reconcile_receipt_page_local(&account, before)?;
                Ok(Some((account, progress.next_cursor)))
            })
            .await
            {
                receipt_cursor = next;
            }
        }
    }));
    jobs.push(runtime.spawn(async move {
        loop {
            let sender = application.clone();
            let events = events.clone();
            let send_result = tokio::task::spawn_blocking(move || {
                let started = std::time::Instant::now();
                let result = sender.run_send_once_local();
                if matches!(result, Ok(true)) {
                    events(WorkerEvent::SendProcessed(started.elapsed()));
                }
                if let Err(error) = &result {
                    events(WorkerEvent::Error("send", error));
                }
                result
            })
            .await;
            if !matches!(send_result, Ok(Ok(true))) {
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(1),
                    application.wait_for_send(),
                )
                .await;
            }
        }
    }));
    jobs
}
