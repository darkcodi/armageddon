//! Opens the workspace on a thread of its own. The window is there at once and
//! can say what keeps the workspace closed.
use super::{service::Service, *};
use crossbeam_channel::{Select, TryRecvError};
use std::{io::Write, time::Instant};

type Opened = (Backend, Arc<State>);
type Open = Arc<dyn Fn(Context) -> Result<Opened, String> + Send + Sync>;

const BY_HAND: &str = "Armageddon v0.3.0 is still running. Stop its daemon, armageddond, where you started it, then try again.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Opening,
    Stopping,
    /// v0.3.0's background service has the workspace.
    Service,
    Failed(String),
}

impl Phase {
    pub fn text(&self) -> &str {
        match self {
            Self::Opening => "Opening your workspace…",
            Self::Stopping => "Stopping the service…",
            Self::Service => {
                "Armageddon v0.3.0 is still running as a background service. This version works without it, so you can stop it for good."
            }
            Self::Failed(why) => why,
        }
    }
}

pub struct Start {
    ctx: Context,
    open: Open,
    service: Option<Service>,
    phase: Phase,
    result: Receiver<Result<Opened, Phase>>,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Start {
    pub fn new(ctx: Context) -> Self {
        Self::with(ctx, Arc::new(Backend::start), Service::host())
    }

    #[cfg(test)]
    pub fn at(ctx: Context, dir: &std::path::Path, service: Option<Service>) -> Self {
        let dir = dir.to_owned();
        Self::with(ctx, Arc::new(move |ctx| Backend::open(ctx, &dir)), service)
    }

    fn with(ctx: Context, open: Open, service: Option<Service>) -> Self {
        let mut start = Self {
            ctx,
            open,
            service,
            phase: Phase::Opening,
            result: crossbeam_channel::never(),
            cancel: Arc::default(),
            thread: None,
        };
        start.again(false);
        // Most workspaces are ready by the first frame, which then needn't be
        // a page that is gone at once.
        let mut ready = Select::new();
        ready.recv(&start.result);
        let _ = ready.ready_timeout(Duration::from_millis(200));
        drop(ready);
        start
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// Tries again, with v0.3.0's service out of the way if asked to.
    pub fn again(&mut self, stop: bool) {
        self.phase = if stop {
            Phase::Stopping
        } else {
            Phase::Opening
        };
        let (tx, rx) = bounded(1);
        self.result = rx;
        let (ctx, workspace) = (self.ctx.clone(), self.open.clone());
        let (service, cancel) = (self.service.clone(), self.cancel.clone());
        self.thread = thread::Builder::new()
            .name("start".into())
            .spawn(move || {
                let _ = tx.send(open(&ctx, &workspace, service.as_ref(), stop, &cancel));
                ctx.request_repaint();
            })
            .ok();
    }

    pub fn poll(&mut self) -> Option<Opened> {
        let failed = match self.result.try_recv() {
            Ok(Ok(opened)) => return Some(opened),
            Ok(Err(phase)) => phase,
            Err(TryRecvError::Disconnected)
                if matches!(self.phase, Phase::Opening | Phase::Stopping) =>
            {
                Phase::Failed("Armageddon could not open your workspace.".into())
            }
            Err(_) => return None,
        };
        // `eprintln!` would end the app if nobody reads this.
        let _ = writeln!(std::io::stderr(), "armageddon: {}", failed.text());
        self.phase = failed;
        None
    }
}

impl Drop for Start {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn open(
    ctx: &Context,
    workspace: &Open,
    service: Option<&Service>,
    stop: bool,
    cancel: &AtomicBool,
) -> Result<Opened, Phase> {
    let stopped = service.filter(|_| stop);
    if let Some(service) = stopped {
        service.stop(cancel).map_err(Phase::Failed)?;
    }
    let until = Instant::now() + stopped.map_or(Duration::ZERO, |s| s.patience);
    loop {
        match workspace(ctx.clone()) {
            Err(why) if why == store::DAEMON => {}
            result => return result.map_err(Phase::Failed),
        }
        if Instant::now() < until && !cancel.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        return Err(match service {
            Some(service) if !service.running(cancel) => Phase::Failed(BY_HAND.into()),
            Some(service) if stop => Phase::Failed(service.advice()),
            Some(_) => Phase::Service,
            None => Phase::Failed(BY_HAND.into()),
        });
    }
}
