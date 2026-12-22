//! Opens the workspace on a thread of its own. The window is there at once and
//! can say what keeps the workspace closed.
use super::*;
use crossbeam_channel::{Select, TryRecvError};
use std::io::Write;

type Opened = (Backend, Arc<State>);
type Open = Arc<dyn Fn(Context) -> Result<Opened, String> + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Opening,
    Failed(String),
}

impl Phase {
    pub fn text(&self) -> &str {
        match self {
            Self::Opening => "Opening your workspace…",
            Self::Failed(why) => why,
        }
    }
}

pub struct Start {
    ctx: Context,
    open: Open,
    phase: Phase,
    result: Receiver<Result<Opened, String>>,
    thread: Option<JoinHandle<()>>,
}

impl Start {
    pub fn new(ctx: Context) -> Self {
        Self::with(ctx, Arc::new(Backend::start))
    }

    #[cfg(test)]
    pub fn at(ctx: Context, dir: &std::path::Path) -> Self {
        let dir = dir.to_owned();
        Self::with(ctx, Arc::new(move |ctx| Backend::open(ctx, &dir)))
    }

    fn with(ctx: Context, open: Open) -> Self {
        let mut start = Self {
            ctx,
            open,
            phase: Phase::Opening,
            result: crossbeam_channel::never(),
            thread: None,
        };
        start.again();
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

    pub fn again(&mut self) {
        self.phase = Phase::Opening;
        let (tx, rx) = bounded(1);
        self.result = rx;
        let (ctx, open) = (self.ctx.clone(), self.open.clone());
        self.thread = thread::Builder::new()
            .name("start".into())
            .spawn(move || {
                let _ = tx.send(open(ctx.clone()));
                ctx.request_repaint();
            })
            .ok();
    }

    pub fn poll(&mut self) -> Option<Opened> {
        let failed = match self.result.try_recv() {
            Ok(Ok(opened)) => return Some(opened),
            Ok(Err(why)) => why,
            Err(TryRecvError::Disconnected) if self.phase == Phase::Opening => {
                "Armageddon could not open your workspace.".into()
            }
            Err(_) => return None,
        };
        // `eprintln!` would end the app if nobody reads this.
        let _ = writeln!(std::io::stderr(), "armageddon: {failed}");
        self.phase = Phase::Failed(failed);
        None
    }
}

impl Drop for Start {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
