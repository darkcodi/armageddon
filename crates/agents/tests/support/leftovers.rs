//! An admitted run's leftovers as Claude Code 2.1.351 lays them out
//! (measured for a `-p` stream-json run), planted for tests.
#![allow(dead_code, clippy::unwrap_used)]

use std::{
    fs,
    path::{Path, PathBuf},
};

use armageddon_agents::claude::leftovers::{Run, make_tmp, slug};

pub struct Planted {
    pub config: PathBuf,
    pub run: Run,
    /// `projects/<slug>`.
    pub folder: PathBuf,
}

/// Plants every part `run` can leave in `config` and its tmp folder.
pub fn plant(config: &Path, run: &Run) -> Planted {
    let id = run.session.as_str();
    let folder = config.join("projects").join(slug(&run.cwd));
    fs::create_dir_all(folder.join(id).join("tool-results")).unwrap();
    fs::create_dir_all(folder.join(id).join("subagents")).unwrap();
    fs::write(folder.join(id).join("tool-results/bpbkwgqwc.txt"), "out").unwrap();
    fs::write(folder.join(id).join("subagents/agent.jsonl"), "{}").unwrap();
    fs::write(folder.join(format!("{id}.jsonl")), "{}\n").unwrap();
    fs::create_dir_all(config.join("session-env").join(id)).unwrap();
    make_tmp(&run.tmp).unwrap();
    let task = run
        .tmp
        .join("claude-1000")
        .join(slug(&run.cwd))
        .join(id)
        .join("tasks");
    fs::create_dir_all(&task).unwrap();
    fs::create_dir_all(run.tmp.join("claude-1000/bash-edit-diff")).unwrap();
    fs::write(task.join("bgc0l0xcr.output"), "bg").unwrap();
    Planted {
        config: config.to_owned(),
        run: run.clone(),
        folder,
    }
}

fn there(p: &Path) -> bool {
    p.symlink_metadata().is_ok()
}

impl Planted {
    /// The parts still there, by name.
    pub fn left(&self) -> Vec<&'static str> {
        let id = self.run.session.as_str();
        [
            ("transcript", self.folder.join(format!("{id}.jsonl"))),
            ("results", self.folder.join(id)),
            ("folder", self.folder.clone()),
            ("session-env", self.config.join("session-env").join(id)),
            ("tmp", self.run.tmp.clone()),
        ]
        .into_iter()
        .filter(|(_, p)| there(p))
        .map(|(n, _)| n)
        .collect()
    }
}
