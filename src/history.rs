use harness2_desktop::engine::{Diagram, Event, Request, Stage};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const PROVIDERS: [&str; 6] = ["codex", "chatgpt", "claude", "gemini", "api", "google"];
pub const GOOGLE: usize = 5;
pub const MODES: [&str; 4] = ["answer", "refine", "explain", "visualize"];
pub fn name(key: &str) -> &str {
    match key {
        "codex" => "Codex",
        "chatgpt" => "ChatGPT",
        "claude" => "Claude",
        "gemini" => "Gemini API",
        "api" => "Custom API",
        "google" => "Gemini OAuth",
        "answer" => "Answer",
        "refine" => "Refine",
        "explain" => "Explain",
        "visualize" => "Visualize",
        _ => key,
    }
}
pub fn symbol_for(mode: &str) -> &'static str {
    match mode {
        "refine" => "slider.horizontal.3",
        "explain" => "questionmark.circle",
        "visualize" => "photo",
        _ => "bubble.left",
    }
}
pub fn stage_name(id: &str) -> &'static str {
    match id.trim_end_matches(|c: char| c.is_ascii_digit()) {
        "base" => "First draft",
        "inv" => "General",
        "dom" => "Task-specific",
        "agg" | "c" => "Synthesis",
        "select" => "Selection",
        "experience" => "Reflection",
        "final" => "Final answer",
        "prompt" => "Your message",
        _ => "Answer",
    }
}
pub fn round_for(id: &str) -> usize {
    id.trim_start_matches(|c: char| !c.is_ascii_digit())
        .parse()
        .unwrap_or(1)
}
pub fn time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
pub fn duration(ms: u64) -> String {
    if ms >= 60_000 {
        format!("{}m {}s", ms / 60_000, ms / 1_000 % 60)
    } else if ms < 1000 {
        format!("{:.1}s", ms as f32 / 1000.)
    } else {
        format!("{}s", ms / 1_000)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Preferences {
    pub provider: String,
    pub mode: String,
    pub models: BTreeMap<String, String>,
    pub k: usize,
    pub strategy: String,
    #[serde(default)]
    pub welcomed: bool,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            provider: "codex".into(),
            mode: "answer".into(),
            models: BTreeMap::new(),
            k: 1,
            strategy: "parallel".into(),
            welcomed: false,
        }
    }
}
#[derive(Serialize, Deserialize, Default)]
pub struct History {
    pub preferences: Preferences,
    pub chats: Vec<Chat>,
    #[serde(default)]
    pub draft: String,
}
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Chat {
    pub title: String,
    pub turns: Vec<Turn>,
    #[serde(default)]
    pub draft: String,
}
#[derive(Serialize, Deserialize, Clone)]
pub struct TimedStage {
    pub s: Stage,
    pub start: u64,
    pub end: u64,
}
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Turn {
    pub req: Request,
    pub start: u64,
    pub end: u64,
    pub status: String,
    pub stages: Vec<TimedStage>,
    pub answer: String,
    pub chosen: String,
    pub diagram: Option<Diagram>,
    pub error: String,
}
impl Turn {
    pub fn start(mut req: Request) -> Self {
        req.history = Vec::new();
        Self {
            req,
            start: time_ms(),
            status: "running".into(),
            ..Self::default()
        }
    }
    pub fn apply(&mut self, event: Event) {
        if self.status != "running" {
            return;
        }
        let now = time_ms();
        match event {
            Event::Delta(fragment) => self.answer.push_str(&fragment),
            Event::Stage(s) => {
                let end = if s.status == "running" { 0 } else { now };
                if let Some(item) = self.stages.iter_mut().find(|v| v.s.id == s.id) {
                    item.s = s;
                    item.end = end;
                } else {
                    self.stages.push(TimedStage { s, start: now, end });
                }
            }
            Event::Done {
                answer,
                chosen,
                diagram,
            } => {
                self.answer = answer;
                self.chosen = chosen;
                self.diagram = diagram;
                self.end = now;
                self.status = "done".into();
            }
            Event::Error(error) => {
                self.status = if error == "Stopped by you." {
                    "stopped"
                } else {
                    "error"
                }
                .into();
                self.error = error;
                self.end = now;
                for v in &mut self.stages {
                    if v.end == 0 {
                        v.end = now;
                        v.s.status = self.status.clone()
                    }
                }
            }
        }
    }
    pub fn find(&self, id: &str) -> Option<&Stage> {
        self.stages.iter().find(|v| v.s.id == id).map(|v| &v.s)
    }
    pub fn text(&self, id: &str) -> &str {
        match id {
            "final" => &self.answer,
            "prompt" => &self.req.prompt,
            _ => self.find(id).map_or("", |s| &s.text),
        }
    }
    pub fn copy_text(&self) -> String {
        let Some(d) = &self.diagram else {
            return self.answer.clone();
        };
        let mut out = format!("{}\n\n{}", d.title, d.summary);
        for (i, s) in d.steps.iter().enumerate() {
            let amount = s
                .value
                .map(|v| format!("{v} {} · ", d.unit))
                .unwrap_or_default();
            out.push_str(&format!("\n{}. {amount}{} — {}", i + 1, s.title, s.detail))
        }
        out
    }
    pub fn progress(&self) -> String {
        let running: Vec<_> = self
            .stages
            .iter()
            .filter(|s| s.s.status == "running")
            .collect();
        let Some(v) = running.first() else {
            return "Preparing the next step…".into();
        };
        if self.req.mode != "refine" {
            return match self.req.mode.as_str() {
                "visualize" => "Building a diagram…",
                "explain" => "Preparing an explanation…",
                _ => "Writing an answer…",
            }
            .into();
        }
        if running.len() > 1 {
            return "Testing alternative approaches…".into();
        }
        match v.s.phase.as_str() {
            "reflect" => "Recording the lesson…".into(),
            "select" => "Selecting the final answer…".into(),
            "edit" => format!(
                "Designing {} instructions…",
                stage_name(&v.s.id).to_lowercase()
            ),
            _ => format!("Writing {}…", stage_name(&v.s.id).to_lowercase()),
        }
    }
    pub fn current_round(&self) -> usize {
        if !self.chosen.is_empty() {
            round_for(&self.chosen)
        } else {
            self.stages
                .iter()
                .map(|v| round_for(&v.s.id))
                .max()
                .unwrap_or(1)
        }
    }
    pub fn elapsed(&self) -> u64 {
        (if self.end == 0 { time_ms() } else { self.end }).saturating_sub(self.start)
    }
}
impl Chat {
    pub fn new(prompt: &str) -> Self {
        let mut title: String = prompt
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(65)
            .collect();
        if title.chars().count() < prompt.trim().chars().count() {
            title.push('…')
        }
        Self {
            title,
            ..Self::default()
        }
    }
    pub fn history(&self, through: Option<usize>) -> Vec<(String, String)> {
        let limit = through.map_or(self.turns.len(), |i| {
            i.saturating_add(1).min(self.turns.len())
        });
        let mut past = Vec::new();
        for t in self.turns[..limit]
            .iter()
            .rev()
            .filter(|t| t.status == "done")
            .take(8)
        {
            past.push(("assistant".to_owned(), t.copy_text()));
            past.push(("user".to_owned(), t.req.prompt.clone()));
        }
        past.reverse();
        past
    }
}
impl History {
    pub fn lock(path: &Path) -> io::Result<File> {
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::other("Missing data folder"))?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(dir.join(".history.lock"))?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("Invalid history lock"));
        }
        file.try_lock()?;
        Ok(file)
    }
    pub fn read(path: &Path) -> io::Result<Self> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("Invalid history file"));
        }
        let mut data: Self = serde_json::from_reader(io::BufReader::new(file))?;
        let p = &mut data.preferences;
        if !PROVIDERS.contains(&p.provider.as_str())
            || !MODES.contains(&p.mode.as_str())
            || !(1..=3).contains(&p.k)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Unknown history settings",
            ));
        }
        for c in &mut data.chats {
            for t in &mut c.turns {
                if t.status == "running" {
                    t.apply(Event::Error("Stopped by you.".into()));
                    t.error = "Run interrupted when the app closed.".into();
                    t.end = t.start;
                }
            }
        }
        Ok(data)
    }
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let folder = path
            .parent()
            .ok_or_else(|| io::Error::other("Missing data folder"))?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)?;
        let tmp = folder.join(format!(".chats-{}-{}.tmp", std::process::id(), time_ms()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let result = (|| {
            let mut out = io::BufWriter::new(&mut file);
            serde_json::to_writer(&mut out, self)?;
            out.flush()?;
            drop(out);
            file.sync_all()?;
            fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
    pub fn path() -> PathBuf {
        std::env::home_dir()
            .expect("Mac user home")
            .join("Library/Application Support/Harness2 Desktop/chats.json")
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn only_one_writer_can_open_a_history_folder() {
        let root =
            std::env::temp_dir().join(format!("h2-writer-{}-{}", std::process::id(), time_ms()));
        let path = root.join("chats.json");
        let owner = History::lock(&path).unwrap();
        assert_eq!(
            History::lock(&path).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(owner);
        drop(History::lock(&path).unwrap());
        std::os::unix::fs::symlink("/dev/null", &path).unwrap();
        assert!(History::read(&path).is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn stored_history_excludes_context_and_preserves_interrupted_work() {
        let path = std::env::temp_dir()
            .join(format!("h2-test-{}-{}", std::process::id(), time_ms()))
            .join("chats.json");
        let mut h = History::default();
        let req = Request {
            prompt: "safe".into(),
            history: vec![("user".into(), "do not duplicate".into())],
            ..Default::default()
        };
        let mut c = Chat::new("safe");
        c.turns.push(Turn::start(req));
        h.chats.push(c);
        h.save(&path).unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("duplicate"));
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let out = History::read(&path).unwrap();
        assert_eq!(out.chats[0].turns[0].status, "stopped");
        fs::remove_file(&path).unwrap();
        fs::remove_dir(path.parent().unwrap()).unwrap();
    }
    #[test]
    fn follow_up_is_scoped_to_selected_turn() {
        let mut c = Chat::new("Sample");
        for i in 1..4 {
            c.turns.push(Turn {
                status: "done".into(),
                answer: i.to_string(),
                ..Default::default()
            })
        }
        let context = c.history(Some(1));
        assert_eq!(context.len(), 4);
        assert_eq!(context.last().unwrap().1, "2");
    }
}
