use std::time::Duration;

use crossterm::event::{self, Event as CrosstermEvent, KeyEvent, KeyEventKind};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
pub enum Event {
    Key(KeyEvent),
    Resize(u16, u16),
    Tick,
}

pub struct EventHandler {
    rx: mpsc::Receiver<Event>,
    cancel: CancellationToken,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl EventHandler {
    pub fn new(tick_rate: Duration) -> Self {
        let (tx, rx) = mpsc::channel(64);
        let cancel = CancellationToken::new();
        let token = cancel.clone();

        let worker = std::thread::spawn(move || {
            loop {
                if token.is_cancelled() {
                    break;
                }
                let has_event = match event::poll(tick_rate) {
                    Ok(v) => v,
                    Err(e) => {
                        log::warn!("event poll error: {}", e);
                        break;
                    }
                };
                if has_event {
                    match event::read() {
                        Ok(CrosstermEvent::Key(key))
                            if key.kind == KeyEventKind::Press
                                && tx.blocking_send(Event::Key(key)).is_err() =>
                        {
                            break;
                        }
                        Ok(CrosstermEvent::Key(_)) => {}
                        Ok(CrosstermEvent::Resize(w, h)) => {
                            let _ = tx.blocking_send(Event::Resize(w, h));
                        }
                        Err(e) => {
                            log::warn!("event read error: {}", e);
                            break;
                        }
                        _ => {}
                    }
                }
                // Timeouts only let the worker observe cancellation. No idle frame.
            }
        });

        Self {
            rx,
            cancel,
            worker: Some(worker),
        }
    }

    pub async fn next(&mut self) -> Option<Event> {
        self.rx.recv().await
    }

    pub fn stop(&mut self) {
        self.cancel.cancel();
        self.rx.close(); // Wake a sender blocked on a full keyboard queue before joining.
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for EventHandler {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stopping_a_full_input_queue_releases_the_sender() {
        let (tx, rx) = mpsc::channel(1);
        tx.try_send(Event::Resize(1, 1)).unwrap();
        let worker = std::thread::spawn(move || {
            assert!(tx.blocking_send(Event::Resize(2, 2)).is_err());
        });
        let mut handler = EventHandler {
            rx,
            cancel: CancellationToken::new(),
            worker: Some(worker),
        };
        handler.stop();
        handler.stop();
    }
}
