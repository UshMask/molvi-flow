//! Serialized microphone ownership. Commands never wait for a driver on the caller's thread.
use crate::audio::AudioSource;
use crate::shared_audio::Command as AudioCommand;
use crate::{AudioLevelState, AudioRecorder};
use anyhow::{anyhow, Result};
use std::collections::BTreeSet;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, Mutex, Weak,
};
use tokio::sync::oneshot;

type Reply<T> = oneshot::Sender<Result<T, String>>;
enum Command {
    Start {
        pre: bool,
        id: u64,
        cancelled: Arc<AtomicBool>,
        finished: Arc<AtomicBool>,
        reply: Reply<()>,
    },
    Stop {
        id: u64,
        reply: Reply<Vec<f32>>,
    },
    Cancel(u64),
    Subscribe {
        pre: bool,
        id: u64,
        frames: mpsc::SyncSender<Vec<f32>>,
        failed: Arc<AtomicBool>,
        reply: Reply<()>,
    },
    Unsubscribe(u64),
    Rewind(usize, Reply<()>),
    Snapshot(usize, Reply<Vec<f32>>),
}

trait Device: Send + 'static {
    fn start(&mut self) -> Result<()>;
    fn start_with_context(&mut self, _pre: bool) -> Result<()> {
        self.start()
    }
    fn stop(&mut self) -> Result<Vec<f32>>;
    fn close(&mut self) {}
    fn subscribe(
        &mut self,
        _id: u64,
        _pre: bool,
        _frames: mpsc::SyncSender<Vec<f32>>,
        _failed: Arc<AtomicBool>,
    ) -> Result<()> {
        Err(anyhow!("Subscriptions unavailable"))
    }
    fn unsubscribe(&mut self, _id: u64) {}
    fn rewind(&mut self, _seconds: usize) -> Result<()> {
        Err(anyhow!("Rewind unavailable"))
    }
    fn snapshot(&mut self, _seconds: usize) -> Result<Vec<f32>> {
        Err(anyhow!("Rewind unavailable"))
    }
}
impl Device for AudioRecorder {
    fn start(&mut self) -> Result<()> {
        self.start_with_context(false)
    }
    fn start_with_context(&mut self, pre: bool) -> Result<()> {
        self.start_shared()?;
        self.shared_request(|tx| AudioCommand::Begin(pre, tx))
    }
    fn stop(&mut self) -> Result<Vec<f32>> {
        self.shared_request(AudioCommand::End)
    }
    fn close(&mut self) {
        let _ = AudioRecorder::stop(self);
    }
    fn subscribe(
        &mut self,
        id: u64,
        pre: bool,
        frames: mpsc::SyncSender<Vec<f32>>,
        failed: Arc<AtomicBool>,
    ) -> Result<()> {
        self.start_shared()?;
        self.shared_request(|reply| AudioCommand::Subscribe(id, pre, frames, failed, reply))
    }
    fn unsubscribe(&mut self, id: u64) {
        let _ = self.shared_command(AudioCommand::Unsubscribe(id));
    }
    fn rewind(&mut self, seconds: usize) -> Result<()> {
        if seconds == 0 && !self.is_recording() {
            return Ok(());
        }
        self.start_shared()?;
        self.shared_request(|reply| AudioCommand::Rewind(seconds, reply))
    }
    fn snapshot(&mut self, seconds: usize) -> Result<Vec<f32>> {
        self.shared_request(|reply| AudioCommand::Snapshot(seconds, reply))
    }
}

#[derive(Default)]
struct Reservation {
    next_id: u64,
    current: Weak<Lease>,
}

#[derive(Clone)]
pub struct CaptureService {
    commands: mpsc::Sender<Command>,
    reservation: Arc<Mutex<Reservation>>,
}

struct Lease {
    id: u64,
    commands: mpsc::Sender<Command>,
    cancelled: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    stopping: AtomicBool,
}
impl Lease {
    fn cancel(&self) {
        if !self.cancelled.swap(true, Ordering::AcqRel) && !self.finished.load(Ordering::Acquire) {
            let _ = self.commands.send(Command::Cancel(self.id));
        }
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Clones share ownership; dropping the last handle releases only this capture.
#[derive(Clone)]
pub struct CaptureHandle(Arc<Lease>);
impl CaptureHandle {
    pub fn cancel(&self) {
        self.0.cancel();
    }
    pub fn is_finished(&self) -> bool {
        self.0.finished.load(Ordering::Acquire)
    }
    pub fn stop(&self) -> Result<CaptureReply<Vec<f32>>> {
        if self.0.cancelled.load(Ordering::Acquire) || self.is_finished() {
            return Err(anyhow!("Запись уже завершена или отменена"));
        }
        if self.0.stopping.swap(true, Ordering::AcqRel) {
            return Err(anyhow!("Остановка записи уже запрошена"));
        }
        let (reply, result) = oneshot::channel();
        self.0
            .commands
            .send(Command::Stop {
                id: self.0.id,
                reply,
            })
            .map_err(|_| anyhow!("Сервис микрофона остановлен"))?;
        Ok(CaptureReply(result))
    }
}

pub struct CaptureReply<T>(oneshot::Receiver<Result<T, String>>);
impl<T> CaptureReply<T> {
    pub fn wait_blocking(self) -> Result<T> {
        self.0
            .blocking_recv()
            .map_err(|_| anyhow!("Аудиосервис остановлен"))?
            .map_err(|e| anyhow!(e))
    }
    pub async fn wait(self) -> Result<T> {
        self.0
            .await
            .map_err(|_| anyhow!("Сервис микрофона остановлен"))?
            .map_err(|e| anyhow!(e))
    }
}

impl CaptureService {
    pub fn new(level: AudioLevelState) -> Result<Self> {
        Self::new_with_source(level, AudioSource::Microphone)
    }
    pub fn new_with_source(level: AudioLevelState, source: AudioSource) -> Result<Self> {
        Self::with_device(AudioRecorder::new_with_source(level, source)?)
    }
    fn with_device(mut device: impl Device) -> Result<Self> {
        let (commands, rx) = mpsc::channel();
        // The service owns no join handle: closing UI must not join a stuck device driver.
        // The thread owns the device and releases it when all command senders disappear.
        std::thread::Builder::new()
            .name("molvi-capture-control".into())
            .spawn(move || {
                let mut active: Option<(u64, Arc<AtomicBool>, Arc<AtomicBool>)> = None;
                let mut subscribers = BTreeSet::new();
                let mut rewind = false;
                while let Ok(command) = rx.recv() {
                    match command {
                        Command::Subscribe {
                            id,
                            pre,
                            frames,
                            failed,
                            reply,
                        } => {
                            let result = device
                                .subscribe(id, pre, frames, failed)
                                .map_err(|e| e.to_string());
                            if result.is_ok() {
                                subscribers.insert(id);
                            }
                            let _ = reply.send(result);
                        }
                        Command::Unsubscribe(id) => {
                            device.unsubscribe(id);
                            subscribers.remove(&id);
                        }
                        Command::Rewind(seconds, reply) => {
                            let result = device.rewind(seconds).map_err(|e| e.to_string());
                            rewind = seconds > 0 && result.is_ok();
                            let _ = reply.send(result);
                        }
                        Command::Snapshot(seconds, reply) => {
                            let result = if rewind {
                                device.snapshot(seconds).map_err(|e| e.to_string())
                            } else {
                                Err("Audio Rewind выключен".into())
                            };
                            let _ = reply.send(result);
                        }
                        Command::Start {
                            pre,
                            id,
                            cancelled,
                            finished,
                            reply,
                        } => {
                            if cancelled.load(Ordering::Acquire) {
                                finished.store(true, Ordering::Release);
                                let _ = reply.send(Err("Запись отменена".into()));
                                continue;
                            }
                            if active.as_ref().is_some_and(|a| a.1.load(Ordering::Acquire)) {
                                let (_, _, previous_finished) = active.take().unwrap();
                                let _ = device.stop();
                                previous_finished.store(true, Ordering::Release);
                            }
                            if active.is_some() {
                                finished.store(true, Ordering::Release);
                                let _ = reply.send(Err("Микрофон занят другой записью".into()));
                                continue;
                            }
                            match device.start_with_context(pre) {
                                Ok(()) if !cancelled.load(Ordering::Acquire) => {
                                    active = Some((id, cancelled, finished));
                                    let _ = reply.send(Ok(()));
                                }
                                result => {
                                    let _ = device.stop();
                                    finished.store(true, Ordering::Release);
                                    let message = result
                                        .err()
                                        .map(|e| e.to_string())
                                        .unwrap_or_else(|| "Запись отменена".into());
                                    let _ = reply.send(Err(message));
                                }
                            }
                        }
                        Command::Stop { id, reply } => {
                            if active.as_ref().is_some_and(|a| a.0 == id) {
                                let (_, cancelled, finished) = active.take().unwrap();
                                let result = device.stop().map_err(|e| e.to_string());
                                finished.store(true, Ordering::Release);
                                let result = if cancelled.load(Ordering::Acquire) {
                                    Err("Запись отменена".into())
                                } else {
                                    result
                                };
                                let _ = reply.send(result);
                            } else {
                                let _ = reply.send(Err("Запись уже завершена".into()));
                            }
                        }
                        Command::Cancel(id) => {
                            if active.as_ref().is_some_and(|a| a.0 == id) {
                                let (_, _, finished) = active.take().unwrap();
                                let _ = device.stop();
                                finished.store(true, Ordering::Release);
                            }
                        }
                    }
                    if active.is_none() && subscribers.is_empty() && !rewind {
                        device.close();
                    }
                }
                if let Some((_, _, finished)) = active {
                    let _ = device.stop();
                    finished.store(true, Ordering::Release);
                }
                device.close();
            })?;
        Ok(Self {
            commands,
            reservation: Arc::new(Mutex::new(Reservation::default())),
        })
    }

    /// Bounded, independent consumer. Dropping it never stops a foreground recording.
    pub fn subscribe(&self) -> Result<(AudioSubscription, CaptureReply<()>)> {
        self.subscribe_with_context(false)
    }
    pub fn subscribe_with_context(
        &self,
        pre: bool,
    ) -> Result<(AudioSubscription, CaptureReply<()>)> {
        let mut reservation = self.reservation.lock().unwrap_or_else(|e| e.into_inner());
        reservation.next_id = reservation
            .next_id
            .checked_add(1)
            .ok_or_else(|| anyhow!("Исчерпаны идентификаторы"))?;
        let id = reservation.next_id;
        let (frames, receiver) = mpsc::sync_channel(32);
        let failed = Arc::new(AtomicBool::new(false));
        let (reply, ready) = oneshot::channel();
        self.commands
            .send(Command::Subscribe {
                pre,
                id,
                frames,
                failed: failed.clone(),
                reply,
            })
            .map_err(|_| anyhow!("Аудиосервис остановлен"))?;
        Ok((
            AudioSubscription {
                id,
                commands: self.commands.clone(),
                receiver,
                failed,
            },
            CaptureReply(ready),
        ))
    }
    pub fn set_rewind(&self, seconds: usize) -> Result<CaptureReply<()>> {
        let (reply, result) = oneshot::channel();
        self.commands
            .send(Command::Rewind(seconds.min(120), reply))
            .map_err(|_| anyhow!("Аудиосервис остановлен"))?;
        Ok(CaptureReply(result))
    }
    pub fn snapshot(&self, seconds: usize) -> Result<CaptureReply<Vec<f32>>> {
        let (reply, result) = oneshot::channel();
        self.commands
            .send(Command::Snapshot(seconds.min(120), reply))
            .map_err(|_| anyhow!("Аудиосервис остановлен"))?;
        Ok(CaptureReply(result))
    }

    /// Reservation and command enqueue happen synchronously, before a later stop/cancel.
    pub fn begin(&self) -> Result<(CaptureHandle, CaptureReply<()>)> {
        self.begin_with_context(false)
    }
    pub fn begin_with_context(&self, pre: bool) -> Result<(CaptureHandle, CaptureReply<()>)> {
        let mut reservation = self.reservation.lock().unwrap_or_else(|e| e.into_inner());
        if reservation.current.upgrade().is_some_and(|lease| {
            !lease.cancelled.load(Ordering::Acquire) && !lease.finished.load(Ordering::Acquire)
        }) {
            return Err(anyhow!(
                "Микрофон занят: остановите текущую диктовку или тест микрофона"
            ));
        }
        reservation.next_id = reservation
            .next_id
            .checked_add(1)
            .ok_or_else(|| anyhow!("Исчерпаны идентификаторы записи"))?;
        let lease = Arc::new(Lease {
            id: reservation.next_id,
            commands: self.commands.clone(),
            cancelled: Arc::new(AtomicBool::new(false)),
            finished: Arc::new(AtomicBool::new(false)),
            stopping: AtomicBool::new(false),
        });
        let (reply, result) = oneshot::channel();
        self.commands
            .send(Command::Start {
                pre,
                id: lease.id,
                cancelled: lease.cancelled.clone(),
                finished: lease.finished.clone(),
                reply,
            })
            .map_err(|_| anyhow!("Сервис микрофона остановлен"))?;
        reservation.current = Arc::downgrade(&lease);
        Ok((CaptureHandle(lease), CaptureReply(result)))
    }
}

/// Mono 16 kHz frames. A stalled subscriber is disconnected, never silently spliced.
pub struct AudioSubscription {
    id: u64,
    commands: mpsc::Sender<Command>,
    receiver: mpsc::Receiver<Vec<f32>>,
    failed: Arc<AtomicBool>,
}
impl AudioSubscription {
    pub fn recv_timeout(&self, timeout: std::time::Duration) -> Result<Option<Vec<f32>>> {
        if self.failed.load(Ordering::Acquire) {
            return Err(anyhow!("Поток аудио прерван или обработчик не успевает"));
        }
        match self.receiver.recv_timeout(timeout) {
            Ok(frame) => Ok(Some(frame)),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(anyhow!("Поток аудио завершился")),
        }
    }
}
impl Drop for AudioSubscription {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Unsubscribe(self.id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    struct SharedDevice {
        open: bool,
        opens: Arc<AtomicUsize>,
        closes: mpsc::Sender<()>,
    }
    impl SharedDevice {
        fn open(&mut self) {
            if !self.open {
                self.open = true;
                self.opens.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
    impl Device for SharedDevice {
        fn start(&mut self) -> Result<()> {
            self.open();
            Ok(())
        }
        fn stop(&mut self) -> Result<Vec<f32>> {
            assert!(self.open);
            Ok(vec![0.1; 16000])
        }
        fn subscribe(
            &mut self,
            _: u64,
            _: bool,
            _: mpsc::SyncSender<Vec<f32>>,
            _: Arc<AtomicBool>,
        ) -> Result<()> {
            self.open();
            Ok(())
        }
        fn rewind(&mut self, seconds: usize) -> Result<()> {
            if seconds > 0 {
                self.open();
            }
            Ok(())
        }
        fn snapshot(&mut self, _: usize) -> Result<Vec<f32>> {
            assert!(self.open);
            Ok(vec![0.2; 16000])
        }
        fn close(&mut self) {
            if self.open {
                self.open = false;
                let _ = self.closes.send(());
            }
        }
    }
    #[tokio::test]
    async fn foreground_subscribers_and_rewind_share_one_device_until_last_release() {
        let opens = Arc::new(AtomicUsize::new(0));
        let (closes, closed) = mpsc::channel();
        let service = CaptureService::with_device(SharedDevice {
            open: false,
            opens: opens.clone(),
            closes,
        })
        .unwrap();
        let (first, ready) = service.subscribe().unwrap();
        ready.wait().await.unwrap();
        let (second, ready) = service.subscribe().unwrap();
        ready.wait().await.unwrap();
        service.set_rewind(30).unwrap().wait().await.unwrap();
        let (recording, ready) = service.begin().unwrap();
        ready.wait().await.unwrap();
        drop(first);
        assert_eq!(recording.stop().unwrap().wait().await.unwrap().len(), 16000);
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        drop(second);
        assert_eq!(
            service.snapshot(30).unwrap().wait().await.unwrap().len(),
            16000
        );
        assert!(closed.try_recv().is_err());
        service.set_rewind(0).unwrap().wait().await.unwrap();
        closed
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap();
        assert!(service.snapshot(30).unwrap().wait().await.is_err());
        let (recording, ready) = service.begin().unwrap();
        ready.wait().await.unwrap();
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        recording.cancel();
        closed
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap();
    }
    struct FakeDevice {
        gate: Option<mpsc::Receiver<()>>,
        stop_gate: Option<mpsc::Receiver<()>>,
        started: mpsc::Sender<()>,
        live: Arc<AtomicUsize>,
        stopped: mpsc::Sender<()>,
    }
    impl Device for FakeDevice {
        fn start(&mut self) -> Result<()> {
            let _ = self.started.send(());
            if let Some(gate) = self.gate.take() {
                let _ = gate.recv();
            }
            assert_eq!(
                self.live.fetch_add(1, Ordering::SeqCst),
                0,
                "overlapping device streams"
            );
            Ok(())
        }
        fn stop(&mut self) -> Result<Vec<f32>> {
            if let Some(gate) = self.stop_gate.take() {
                let _ = gate.recv();
            }
            assert_eq!(self.live.fetch_sub(1, Ordering::SeqCst), 1);
            let _ = self.stopped.send(());
            Ok(vec![0.1; 16000])
        }
    }
    fn fixture() -> (
        CaptureService,
        mpsc::Sender<()>,
        mpsc::Receiver<()>,
        mpsc::Receiver<()>,
    ) {
        let (gate_tx, gate) = mpsc::channel();
        let (started, started_rx) = mpsc::channel();
        let (stopped, stopped_rx) = mpsc::channel();
        let device = FakeDevice {
            gate: Some(gate),
            stop_gate: None,
            started,
            stopped,
            live: Arc::new(AtomicUsize::new(0)),
        };
        (
            CaptureService::with_device(device).unwrap(),
            gate_tx,
            started_rx,
            stopped_rx,
        )
    }
    async fn ready<T>(reply: CaptureReply<T>) -> Result<T> {
        tokio::time::timeout(std::time::Duration::from_secs(2), reply.wait())
            .await
            .unwrap()
    }
    #[tokio::test]
    async fn cancellation_during_start_releases_before_retry_and_old_cancel_is_harmless() {
        let (service, gate, started, stopped) = fixture();
        let (old, old_ready) = service.begin().unwrap();
        started
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        assert!(service.begin().is_err());
        old.cancel();
        let (new, new_ready) = service.begin().unwrap();
        gate.send(()).unwrap();
        assert!(ready(old_ready).await.is_err());
        ready(new_ready).await.unwrap();
        old.cancel();
        let samples = ready(new.stop().unwrap()).await.unwrap();
        assert_eq!(samples.len(), 16000);
        assert!(new.stop().is_err());
        assert_eq!(stopped.try_iter().count(), 2);
    }
    #[tokio::test]
    async fn stop_queued_before_initialization_completes_is_not_lost() {
        let (service, gate, _, _) = fixture();
        let (handle, initialized) = service.begin().unwrap();
        let stopping = handle.stop().unwrap();
        assert!(handle.stop().is_err());
        gate.send(()).unwrap();
        ready(initialized).await.unwrap();
        assert_eq!(ready(stopping).await.unwrap().len(), 16000);
    }
    #[tokio::test]
    async fn device_failures_are_reported_and_do_not_keep_the_reservation_busy() {
        struct FailingDevice(bool);
        impl Device for FailingDevice {
            fn start(&mut self) -> Result<()> {
                if std::mem::take(&mut self.0) {
                    return Err(anyhow!("device unavailable"));
                }
                Ok(())
            }
            fn stop(&mut self) -> Result<Vec<f32>> {
                Err(anyhow!("device disconnected"))
            }
        }
        let service = CaptureService::with_device(FailingDevice(true)).unwrap();
        let (failed, initialized) = service.begin().unwrap();
        assert!(ready(initialized)
            .await
            .unwrap_err()
            .to_string()
            .contains("device unavailable"));
        assert!(failed.is_finished());
        let (next, initialized) = service.begin().unwrap();
        ready(initialized).await.unwrap();
        assert!(ready(next.stop().unwrap())
            .await
            .unwrap_err()
            .to_string()
            .contains("device disconnected"));
        assert!(next.is_finished());
        assert!(service.begin().is_ok());
    }

    #[tokio::test]
    async fn cancellation_during_slow_stop_discards_audio_before_next_capture() {
        let (gate_tx, gate) = mpsc::channel();
        let (started, _) = mpsc::channel();
        let (stopped, _) = mpsc::channel();
        let service = CaptureService::with_device(FakeDevice {
            gate: None,
            stop_gate: Some(gate),
            started,
            stopped,
            live: Arc::new(AtomicUsize::new(0)),
        })
        .unwrap();
        let (old, initialized) = service.begin().unwrap();
        ready(initialized).await.unwrap();
        let stopping = old.stop().unwrap();
        old.cancel();
        let (new, initialized) = service.begin().unwrap();
        gate_tx.send(()).unwrap();
        assert!(ready(stopping).await.is_err());
        ready(initialized).await.unwrap();
        assert_eq!(ready(new.stop().unwrap()).await.unwrap().len(), 16000);
    }

    #[tokio::test]
    async fn dropping_last_owner_stops_capture_without_stopping_another_owner() {
        let (service, gate, _, stopped) = fixture();
        let (owner, initialized) = service.begin().unwrap();
        gate.send(()).unwrap();
        ready(initialized).await.unwrap();
        let clone = owner.clone();
        drop(owner);
        assert!(service.begin().is_err());
        drop(clone);
        stopped
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        let (new, initialized) = service.begin().unwrap();
        ready(initialized).await.unwrap();
        ready(new.stop().unwrap()).await.unwrap();
    }
}
