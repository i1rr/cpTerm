use crate::action::Action;
use std::sync::Arc;
use tokio::sync::{Semaphore, mpsc};

#[derive(Clone)]
pub(crate) struct Scans {
    slots: Arc<Semaphore>,
    tx: mpsc::UnboundedSender<Action>,
}

impl Scans {
    pub fn new(tx: mpsc::UnboundedSender<Action>) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(2)),
            tx,
        }
    }

    pub fn submit<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
        reply: impl FnOnce(Result<T, String>) -> Action + Send + 'static,
    ) -> tokio::task::AbortHandle {
        let Self { slots, tx } = self.clone();
        tokio::spawn(async move {
            let Ok(permit) = slots.acquire_owned().await else {
                return;
            };
            let result = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                work()
            })
            .await
            .map_err(|e| e.to_string());
            let _ = tx.send(reply(result));
        })
        .abort_handle()
    }
}
