use crate::history::{Chat, PROVIDERS, TimedStage, Turn};
use harness2_desktop::engine::{Request, Stage};
use serde::Deserialize;
use std::{
    ffi::{CStr, CString, OsStr},
    fs::File,
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    },
    path::{Component, Path},
    time::{SystemTime, UNIX_EPOCH},
};

const LIMIT: usize = 20;
const DIRECTORY: i32 = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
const ARTIFACT: i32 = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;

pub fn recent() -> Vec<Chat> {
    std::env::home_dir()
        .map(|home| import_from(&home.join(".local/share/harness2/runs/personal")))
        .unwrap_or_default()
}

fn open(parent: &File, component: &OsStr, flags: i32) -> io::Result<File> {
    let component = CString::new(component.as_bytes())?;
    // SAFETY: The parent descriptor and nul-terminated single component outlive this call.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), component.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: A successful openat call returns a newly owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn open_absolute(path: &Path) -> io::Result<File> {
    let mut parts = path.components();
    if parts.next() != Some(Component::RootDir) {
        return Err(io::Error::other("Expected an absolute run directory."));
    }
    let mut current = File::open("/")?;
    for part in parts {
        let Component::Normal(name) = part else {
            return Err(io::Error::other("Unexpected run path component."));
        };
        current = open(&current, name, DIRECTORY)?;
    }
    Ok(current)
}

fn artifact(run: &File, relative: &str, limit: usize) -> io::Result<String> {
    let mut parent = run.try_clone()?;
    let mut names = relative.split('/').peekable();
    while let Some(name) = names.next() {
        if names.peek().is_some() {
            parent = open(&parent, OsStr::new(name), DIRECTORY)?;
        } else {
            let file = open(&parent, OsStr::new(name), ARTIFACT)?;
            if !file.metadata()?.is_file() {
                return Err(io::Error::other("Expected a regular run artifact."));
            }
            let mut bytes = Vec::new();
            file.take(limit as u64).read_to_end(&mut bytes)?;
            return Ok(String::from_utf8_lossy(&bytes).trim().to_owned());
        }
    }
    Err(io::Error::other("Missing run artifact name."))
}

fn valid_run_name(name: &str) -> bool {
    name.split_once('-').is_some_and(|(provider, suffix)| {
        PROVIDERS.contains(&provider)
            && !suffix.is_empty()
            && suffix
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    })
}

fn run_names(root: &File) -> io::Result<Vec<(SystemTime, String)>> {
    let copy = open(root, OsStr::new("."), DIRECTORY)?;
    // SAFETY: The duplicated open directory descriptor is valid. fdopendir takes
    // ownership only on success.
    let handle = unsafe { libc::fdopendir(copy.as_raw_fd()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    std::mem::forget(copy);
    let mut names = Vec::new();
    loop {
        // SAFETY: The directory stream is owned by this function and has not been closed.
        let entry = unsafe { libc::readdir(handle) };
        if entry.is_null() {
            break;
        }
        // SAFETY: readdir returns a nul-terminated d_name valid until the next call.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        let Ok(name) = name.to_str() else { continue };
        if !valid_run_name(name) {
            continue;
        }
        if let Ok(modified) = open(root, OsStr::new(name), DIRECTORY)
            .and_then(|directory| directory.metadata()?.modified())
        {
            names.push((modified, name.to_owned()));
        }
    }
    // SAFETY: The stream and its descriptor are relinquished exactly once.
    unsafe { libc::closedir(handle) };
    names.sort_unstable_by(|a, b| b.cmp(a));
    Ok(names)
}

fn import_from(path: &Path) -> Vec<Chat> {
    let Ok(root) = open_absolute(path) else {
        return Vec::new();
    };
    run_names(&root)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(modified, name)| {
            let folder = open(&root, OsStr::new(&name), DIRECTORY).ok()?;
            if folder.metadata().ok()?.modified().ok()? != modified {
                return None;
            }
            read_run(&folder, name.split_once('-')?.0, modified)
        })
        .take(LIMIT)
        .collect()
}

#[derive(Deserialize)]
struct RunMeta {
    provider: String,
    model: Option<String>,
    mode: String,
    k: usize,
    #[serde(default)]
    desktop: bool,
}

#[derive(Deserialize)]
struct Proposal {
    label: String,
    notes: Option<String>,
}

#[derive(Deserialize)]
struct ModeRecord {
    stages: Vec<Proposal>,
    #[serde(default)]
    fell_back: bool,
}

#[derive(Deserialize)]
struct Experience {
    lesson: Option<String>,
    evidence: Option<String>,
}

#[derive(Deserialize)]
struct Selection {
    ok: bool,
    chosen_label: String,
    why: Option<String>,
    experience: Option<Experience>,
    #[serde(default)]
    fallback: bool,
}

fn stage(id: String, phase: &str, text: String, notes: String, instruction: String) -> TimedStage {
    TimedStage {
        s: Stage {
            id,
            status: "done".into(),
            phase: phase.into(),
            text,
            notes,
            instruction,
        },
        start: 0,
        end: 0,
    }
}

fn small_note(note: Option<String>) -> String {
    note.unwrap_or_default().chars().take(2_000).collect()
}

fn read_run(run: &File, provider: &str, modified: SystemTime) -> Option<Chat> {
    let meta: RunMeta = serde_json::from_str(&artifact(run, "run.json", 4_096).ok()?).ok()?;
    if meta.desktop || meta.provider != provider || !(1..=12).contains(&meta.k) {
        return None;
    }
    let k = meta.k;
    let (token, final_prefix) = match meta.mode.as_str() {
        "parallel" => ("agg", "agg"),
        "sequential" => ("seq", "c"),
        _ => return None,
    };
    let baseline = format!("personal-oc-agg{k}/request");
    let branch = format!("personal-oc-{token}{k}/request");
    let summary: serde_json::Value = serde_json::from_str(
        &artifact(run, &format!("runs/{baseline}/summary.json"), 160_000).ok()?,
    )
    .ok()?;
    if summary["status"] != "ok" {
        return None;
    }
    let record: ModeRecord = serde_json::from_value(summary["modes"][token].clone()).ok()?;
    let selection: Selection = serde_json::from_value(summary["selections"][token].clone()).ok()?;
    if !selection.ok || selection.fallback || record.fell_back || record.stages.is_empty() {
        return None;
    }

    let read_answer = |directory: &str, label: &str| {
        artifact(
            run,
            &format!("executions/{directory}/{label}/answer.txt"),
            3_000,
        )
        .ok()
    };
    let mut stages = Vec::with_capacity((k * 4) + 2);
    for n in 1..=k {
        let label = format!("base{n}");
        let text = read_answer(&baseline, &label)?;
        stages.push(stage(label, "answer", text, String::new(), String::new()));
    }
    let mut have_final = false;
    for proposal in record.stages.into_iter().take(36) {
        let label = proposal.label;
        let expected = (1..=k).any(|n| {
            ["inv", "dom", final_prefix]
                .iter()
                .any(|prefix| label == format!("{prefix}{n}"))
        });
        if !expected || stages.iter().any(|stage| stage.s.id == label) {
            continue;
        }
        if label == selection.chosen_label && label.starts_with(final_prefix) {
            have_final = true;
        }
        let instruction = artifact(
            run,
            &format!("runs/{branch}/harnesses/{label}/systemprompt.md"),
            3_000,
        )
        .ok()?;
        let text = read_answer(&branch, &label)?;
        stages.push(stage(
            label,
            "answer",
            text,
            small_note(proposal.notes),
            instruction,
        ));
    }
    if !have_final {
        return None;
    }
    stages.push(stage(
        "select".into(),
        "select",
        String::new(),
        small_note(selection.why),
        String::new(),
    ));
    if let Some(experience) = selection.experience {
        let lesson = small_note(experience.lesson);
        if !lesson.is_empty() {
            stages.push(stage(
                "experience".into(),
                "reflect",
                small_note(experience.evidence),
                lesson,
                String::new(),
            ));
        }
    }

    let prompt = artifact(run, &format!("runs/{branch}/context/inv1/task.md"), 8_000).ok()?;
    let answer = artifact(run, "answer.txt", 12_000).ok()?;
    if prompt.is_empty() || answer.is_empty() {
        return None;
    }
    let at = modified
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let mut chat = Chat::new(&prompt);
    chat.turns.push(Turn {
        req: Request {
            provider: meta.provider,
            model: meta
                .model
                .filter(|name| name.len() <= 200 && !name.chars().any(char::is_control))
                .unwrap_or_default(),
            mode: "refine".into(),
            prompt,
            k,
            strategy: meta.mode,
            ..Request::default()
        },
        status: "done".into(),
        stages,
        chosen: selection.chosen_label,
        answer,
        start: at,
        end: at,
        ..Turn::default()
    });
    Some(chat)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, os::unix::fs::symlink, path::PathBuf};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let directory = std::env::temp_dir().canonicalize().unwrap();
            let root = directory.join(format!(
                "harness-import-{}-{}",
                std::process::id(),
                crate::history::time_ms()
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }

        fn write(&self, relative: &str, contents: &str) {
            let file = self.0.join(relative);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, contents).unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn completed_cli_run_imports_real_evidence_without_following_links() {
        let fixture = Fixture::new();
        let run = "codex-original";
        let base = "personal-oc-agg1/request";
        let branch = "personal-oc-seq1/request";
        fixture.write(
            &format!("{run}/run.json"),
            r#"{"provider":"codex","model":null,"mode":"sequential","k":1}"#,
        );
        let chosen = "c1";
        let summary = json!({
            "status": "ok",
            "modes": {"seq": {"stages": [
                {"label": "inv1", "notes": "Check timing."},
                {"label": "dom1"},
                {"label": chosen, "notes": "Combine the drafts."}
            ]}},
            "selections": {"seq": {
                "ok": true, "chosen_label": chosen, "why": "Includes time blocks.",
                "experience": {"lesson": "Set a time budget.", "evidence": "The new draft allocates 45 minutes."}
            }}
        });
        fixture.write(
            &format!("{run}/runs/{base}/summary.json"),
            &summary.to_string(),
        );
        fixture.write(
            &format!("{run}/executions/{base}/base1/answer.txt"),
            "First draft",
        );
        for stage in ["inv1", "dom1", chosen] {
            fixture.write(
                &format!("{run}/executions/{branch}/{stage}/answer.txt"),
                "Draft evidence",
            );
            fixture.write(
                &format!("{run}/runs/{branch}/harnesses/{stage}/systemprompt.md"),
                "Test instruction",
            );
        }
        fixture.write(
            &format!("{run}/runs/{branch}/context/inv1/task.md"),
            "Plan a study session.",
        );
        fixture.write(&format!("{run}/answer.txt"), "Final answer");
        symlink(fixture.0.join(run), fixture.0.join("codex-linked")).unwrap();

        let chats = import_from(&fixture.0);
        let [chat] = &chats[..] else {
            panic!("Expected one completed independent CLI run.")
        };
        let turn = &chat.turns[0];
        assert_eq!(turn.req.prompt, "Plan a study session.");
        assert_eq!(turn.req.strategy, "sequential");
        assert_eq!(turn.answer, "Final answer");
        assert_eq!(turn.chosen, chosen);
        assert_eq!(turn.find("base1").unwrap().text, "First draft");
        assert_eq!(turn.find("inv1").unwrap().notes, "Check timing.");
        assert_eq!(turn.find(chosen).unwrap().instruction, "Test instruction");
        assert_eq!(turn.find("experience").unwrap().notes, "Set a time budget.");
        assert!(!serde_json::to_string(chat).unwrap().contains(run));

        let completed_metadata =
            fs::read_to_string(fixture.0.join(format!("{run}/run.json"))).unwrap();
        fixture.write(
            &format!("{run}/run.json"),
            r#"{"provider":"codex","mode":"sequential","k":1,"desktop":true}"#,
        );
        assert!(import_from(&fixture.0).is_empty());
        fixture.write(&format!("{run}/run.json"), &completed_metadata);

        let dir = fixture.0.join(run);
        fs::rename(dir.join("runs"), dir.join("moved-runs")).unwrap();
        symlink(dir.join("moved-runs"), dir.join("runs")).unwrap();
        assert!(import_from(&fixture.0).is_empty());
        fs::remove_file(dir.join("runs")).unwrap();
        fs::rename(dir.join("moved-runs"), dir.join("runs")).unwrap();
        fs::rename(dir.join("answer.txt"), dir.join("moved-answer")).unwrap();
        symlink(dir.join("moved-answer"), dir.join("answer.txt")).unwrap();
        assert!(import_from(&fixture.0).is_empty());
    }
}
