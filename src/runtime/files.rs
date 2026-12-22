//! Give Claude Code a disposable view of the approved Git blobs. Only the
//! resulting text diff can leave this directory, through the Git review flow.
use super::*;
use std::{
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
};

const INVALID: &str = "Unexpected file change in Claude Code’s temporary directory.";
const PREPARE: &str = "Could not prepare temporary copies of the selected files.";
const READ: &[&str] = &["Read", "Grep", "Glob"];
const EDIT: &[&str] = &["Read", "Grep", "Glob", "Edit"];
const WRITE: &[&str] = &["Read", "Grep", "Glob", "Edit", "Write"];

pub(crate) fn grant(role: &str, capability: SubagentCapability) -> Option<&'static str> {
    match role {
        "Subagent" if capability == SubagentCapability::WriteFolders => Some("Edit"),
        "Lead" | "Subagent" => Some("Read"),
        _ => None,
    }
}

pub(super) fn tools(input: &AgentInput) -> Result<&'static [&'static str], String> {
    if input.files.is_empty() {
        return Ok(&[]);
    }
    let key = grant(&input.role, input.capability).ok_or(BAD_REPLY)?;
    if !matches!(
        input.settings.tools.get(key),
        Some(Policy::Ask | Policy::Always)
    ) || input.files.len() > 32
        || input
            .files
            .iter()
            .any(|(name, text)| !valid_path(name) || text.contains('\0'))
        || input.files.values().map(String::len).sum::<usize>() > MAX_FILES
    {
        return Err(
            "Check file permissions and select up to 32 text files totaling at most 128 KiB."
                .into(),
        );
    }
    Ok(if key == "Read" {
        READ
    } else if input.settings.tools.get("Write") == Some(&Policy::Ask) {
        WRITE
    } else {
        EDIT
    })
}

pub(super) struct Snapshot {
    _dir: tempfile::TempDir,
    pub root: std::path::PathBuf,
    pub tools: &'static [&'static str],
}

impl Snapshot {
    pub fn prepare(input: &AgentInput) -> Result<Option<Self>, String> {
        let tools = tools(input)?;
        if tools.is_empty() {
            return Ok(None);
        }
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .map_err(|_| PREPARE)?;
        let root = dir.path().canonicalize().map_err(|_| PREPARE)?;
        for (name, body) in &input.files {
            let path = root.join(name);
            fs::create_dir_all(path.parent().ok_or(PREPARE)?).map_err(|_| PREPARE)?;
            fs::File::create_new(path)
                .and_then(|mut f| f.write_all(body.as_bytes()))
                .map_err(|_| PREPARE)?;
        }
        Ok(Some(Self {
            _dir: dir,
            root,
            tools,
        }))
    }

    pub fn changes(&self, input: &AgentInput) -> Result<BTreeMap<String, String>, String> {
        let mut pending = vec![self.root.clone()];
        let mut remaining = input
            .files
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        let mut changes = BTreeMap::new();
        let mut additions = 0;
        let mut size = 0;
        // Bound traversal even if the child leaves a tree of empty directories.
        let mut entries = input
            .files
            .keys()
            .map(|p| p.split('/').count())
            .sum::<usize>()
            + MAX_ADDITIONS * 12;
        while let Some(dir) = pending.pop() {
            for item in fs::read_dir(dir).map_err(|_| INVALID)? {
                entries = entries.checked_sub(1).ok_or(INVALID)?;
                let item = item.map_err(|_| INVALID)?;
                let path = item.path();
                let name = path
                    .strip_prefix(&self.root)
                    .ok()
                    .and_then(Path::to_str)
                    .filter(|p| valid_path(p))
                    .ok_or(INVALID)?;
                let kind = item.file_type().map_err(|_| INVALID)?;
                if kind.is_dir() {
                    pending.push(path);
                    continue;
                }
                if !kind.is_file() {
                    return Err(INVALID.into());
                }
                let file = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(&path)
                    .map_err(|_| INVALID)?;
                let meta = file.metadata().map_err(|_| INVALID)?;
                if !meta.is_file() || meta.nlink() != 1 || meta.len() > MAX_FILES as u64 {
                    return Err(INVALID.into());
                }
                let mut body = String::new();
                file.take(MAX_FILES as u64 + 1)
                    .read_to_string(&mut body)
                    .map_err(|_| INVALID)?;
                if let Some(old) = input.files.get(name) {
                    remaining.remove(name);
                    if &body == old {
                        continue;
                    }
                } else {
                    additions += 1;
                    if !self.tools.contains(&"Write")
                        || additions > MAX_ADDITIONS
                        || !valid_addition(name, &body)
                    {
                        return Err(INVALID.into());
                    }
                }
                size += body.len();
                if !self.tools.contains(&"Edit") || body.contains('\0') || size > MAX_EDITS {
                    return Err(INVALID.into());
                }
                changes.insert(name.into(), body);
            }
        }
        if !remaining.is_empty() {
            return Err(INVALID.into());
        }
        Ok(changes)
    }
}
