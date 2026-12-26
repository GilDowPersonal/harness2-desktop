use crate::{Action, dialogs::Sheet, history::*, view::*};
use harness2_desktop::{
    chatgpt,
    engine::{self, Event, Request},
    google, providers,
};
use objc2::MainThreadOnly;
use objc2_app_kit::*;
use objc2_foundation::*;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

pub struct Run {
    pub chat: usize,
    pub turn: usize,
    pub id: u64,
    pub cancel: Arc<AtomicBool>,
}
pub struct Auth {
    pub index: usize,
    pub id: u64,
    pub cancel: Arc<AtomicBool>,
}
#[derive(Default)]
pub struct Account {
    pub profile: Option<String>,
    pub installed: bool,
    pub models: Vec<(String, String)>,
}
pub enum Update {
    Run(u64, Event),
    Accounts(Vec<Account>, Vec<chatgpt::Profile>),
    Login(u64, Result<(), String>),
    Removed(usize, Result<(), String>),
    Catalog(String, Vec<(String, String)>),
    Models(usize, Result<Vec<String>, String>),
}
pub const EXAMPLES: [(&str, usize, &str); 3] = [
    (
        "Explain a concept",
        2,
        "Explain how a compiler turns a program into machine code. Use a small example.",
    ),
    (
        "Improve a plan",
        1,
        "How can I plan a focused 45-minute study session? Give me three timed steps and a concrete way to check my progress.",
    ),
    (
        "Visualize a process",
        3,
        "Show how a code change moves from an idea through review and testing to release.",
    ),
];
pub struct Desktop {
    pub window: R<NSWindow>,
    pub root: R<Surface>,
    pub rail: R<Surface>,
    pub header: R<Surface>,
    pub rail_scroll: R<NSScrollView>,
    pub list: R<Surface>,
    pub search: R<NSSearchField>,
    pub filter: String,
    pub scroll: R<NSScrollView>,
    pub thread: R<Surface>,
    pub dock: R<Surface>,
    pub modes: R<Surface>,
    pub input: R<Composer>,
    pub editor: R<NSScrollView>,
    pub placeholder: R<NSTextField>,
    pub inspector: R<Surface>,
    pub graph: R<Surface>,
    pub info: R<NSScrollView>,
    pub detail: R<Surface>,
    pub tabs: R<Surface>,
    pub time: R<NSTextField>,
    pub jump: R<CommandButton>,
    pub sheet: Option<Sheet>,
    pub history: History,
    pub selected: Option<usize>,
    pub turn: usize,
    pub step: String,
    pub round: usize,
    pub steps: bool,
    pub show_rail: bool,
    pub show_graph: bool,
    pub expanded: bool,
    pub accounts: Vec<Account>,
    pub profiles: Vec<chatgpt::Profile>,
    pub refreshing: bool,
    pub active: Option<Run>,
    pub auth: Option<Auth>,
    pub tx: Sender<Update>,
    rx: Receiver<Update>,
    pub serial: u64,
    pub error: String,
    pub message: String,
    pub message_until: Instant,
    pub workers: Vec<thread::JoinHandle<()>>,
    pub exiting: bool,
    pub background: Vec<thread::JoinHandle<()>>,
    pub closing: Arc<AtomicBool>,
    _history_lock: Option<std::fs::File>,
    pub saved: bool,
    pub writable: bool,
    pub last_change: Instant,
    pub last_tick: u64,
}
impl Desktop {
    pub fn new() -> Option<Self> {
        let file = History::path();
        let lock = History::lock(&file);
        if lock
            .as_ref()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock)
        {
            let alert = NSAlert::new(mtm());
            alert.setMessageText(ns_string!("Harness² is already open."));
            alert.setInformativeText(ns_string!(
                "Use the existing window to keep your chats in sync."
            ));
            alert.runModal();
            return None;
        }
        let screen = NSScreen::mainScreen(mtm())
            .map(|s| s.visibleFrame().size)
            .unwrap_or(NSSize::new(1440., 900.));
        let width = (screen.width - 40.).clamp(790., 1420.);
        let height = (screen.height - 44.).clamp(570., 930.);
        let window = base_window(rect(0., 0., width, height), false);
        window.setFrameAutosaveName(ns_string!("Harness2-Main-1"));
        let root = Surface::make(rect(0., 0., width, height));
        style(&root, WHITE, 0., None);
        window.setContentView(Some(&root));
        let r = rect(0., 0., 100., 100.);
        let rail = panel(&root, r, 0xf1f2f7, 0., None);
        let header = panel(&root, r, WHITE, 0., None);
        let search = NSSearchField::initWithFrame(NSSearchField::alloc(mtm()), r);
        search.setPlaceholderString(Some(ns_string!("Search chats")));
        search.setFont(Some(&font(14., REG)));
        rail.addSubview(&search);
        let (rail_scroll, list) = scroll(&rail, r);
        let (scroll, thread) = scroll(&root, r);
        let dock = panel(&root, r, WHITE, 17., Some(0xc9ccdc));
        shadow(&dock, 0.10, 6.);
        let placeholder = label(&dock, r, "Ask Harness² anything…", 16., REG, 0x7a7c8c);
        let (editor, input) = Composer::make(&dock);
        let modes = panel(&root, r, WHITE, 0., None);
        let jump = button(&root, r, Action::Bottom, "", "arrow.down", 15., INK);
        style(&jump, WHITE, 17., Some(BORDER));
        hint(&jump, "Latest message  ⌘J");
        let inspector = panel(&root, r, WHITE, 0., None);
        let graph = panel(&inspector, r, WHITE, 0., None);
        let tabs = panel(&inspector, r, WHITE, 0., None);
        let (info, detail) = crate::view::scroll(&inspector, r);
        let time = label(&inspector, r, "", 12., REG, MUTED);
        time.setAlignment(NSTextAlignment::Right);
        let (tx, rx) = mpsc::channel();
        let loaded = History::read(&file);
        let writable = loaded.is_ok() && lock.is_ok();
        let mut ui = Self {
            window,
            root,
            rail,
            header,
            search,
            filter: String::new(),
            rail_scroll,
            list,
            scroll,
            thread,
            dock,
            modes,
            editor,
            input,
            placeholder,
            jump,
            inspector,
            graph,
            tabs,
            info,
            detail,
            time,
            sheet: None,
            history: loaded.unwrap_or_default(),
            selected: None,
            turn: 0,
            step: String::new(),
            round: 0,
            steps: false,
            show_rail: width >= 1100.,
            show_graph: width >= 870.,
            expanded: false,
            accounts: Vec::new(),
            profiles: Vec::new(),
            refreshing: false,
            active: None,
            auth: None,
            tx,
            rx,
            serial: 0,
            error: if writable {
                String::new()
            } else {
                "Cannot access history. Saving is paused to protect the file.".into()
            },
            background: Vec::new(),
            closing: Arc::new(AtomicBool::new(false)),
            _history_lock: lock.ok(),
            message: String::new(),
            message_until: Instant::now(),
            workers: Vec::new(),
            exiting: false,
            saved: true,
            writable,
            last_change: Instant::now(),
            last_tick: 0,
        };
        ui.input.setString(&ns(&ui.history.draft));
        ui.resize();
        ui.refresh_accounts();
        Some(ui)
    }
    pub fn chat(&self) -> Option<&Chat> {
        self.selected.and_then(|i| self.history.chats.get(i))
    }
    pub fn current(&self) -> Option<&Turn> {
        self.chat()?.turns.get(self.turn)
    }
    pub fn prefs(&self) -> &Preferences {
        &self.history.preferences
    }
    pub fn provider_index(&self) -> usize {
        PROVIDERS
            .iter()
            .position(|&v| v == self.prefs().provider)
            .unwrap_or(0)
    }
    pub fn busy(&self) -> bool {
        self.active.is_some()
            || self.auth.is_some()
            || self.workers.iter().any(|w| !w.is_finished())
    }
    pub fn drained(&self) -> bool {
        self.workers.is_empty() && self.background.is_empty()
    }
    pub fn dirty(&mut self) {
        self.saved = false;
        self.last_change = Instant::now()
    }
    fn save_draft(&mut self) {
        let text = self.input.string().to_string();
        if let Some(i) = self.selected {
            self.history.chats[i].draft = text
        } else {
            self.history.draft = text
        }
    }
    pub fn save(&mut self) {
        if !self.writable || self.saved {
            return;
        }
        self.save_draft();
        match self.history.save(&History::path()) {
            Ok(()) => self.saved = true,
            Err(_) => {
                self.writable = false;
                self.error =
                    "Could not save history. Check available disk space and permissions.".into();
                self.controls()
            }
        }
    }
    pub fn stop_and_save(&mut self) {
        self.closing.store(true, Ordering::Release);
        if let Some(job) = self.auth.take() {
            job.cancel.store(true, Ordering::Release)
        }
        self.stop();
        self.dirty();
        self.save();
    }
    pub fn flash(&mut self, s: &str) {
        self.message = s.into();
        self.message_until = Instant::now() + Duration::from_secs(4);
        self.controls()
    }
    fn focus_turn(&mut self, turn: usize) {
        self.turn = turn;
        self.step.clear();
        self.round = 0;
        self.steps = false;
        scroll_y(&self.info, 0.);
    }
    fn open(&mut self, idx: Option<usize>) {
        if idx.is_some_and(|i| i >= self.history.chats.len()) {
            return;
        }
        self.save_draft();
        self.dirty();
        self.selected = idx;
        let draft = self
            .chat()
            .map_or(self.history.draft.as_str(), |c| &c.draft);
        self.input.setString(&ns(draft));
        self.focus_turn(self.chat().map_or(0, |c| c.turns.len().saturating_sub(1)));
        self.filter.clear();
        self.search.setStringValue(ns_string!(""));
        if self.root.bounds().size.width < 1110. {
            self.show_rail = false
        }
        self.resize();
        self.bottom();
        self.window.makeFirstResponder(Some(&self.input));
    }
    pub fn resize(&mut self) {
        let size = self.root.bounds().size;
        let (w, h) = (size.width, size.height);
        let g = if !self.show_graph {
            0.
        } else if self.expanded {
            (w * 0.49).min(760.)
        } else {
            (w * 0.32).clamp(320., 560.)
        };
        let rail = if self.show_rail && !self.expanded {
            (w * 0.185).clamp(213., 292.)
        } else {
            0.
        };
        let g = if w - g - rail < 423. { 0. } else { g };
        let center = w - rail - g;
        let header = if h < 670. { 50. } else { 58. };
        let full = if center < 545. { 154. } else { 114. };
        let dock_w = (center - 32.).min(900.);
        let dx = rail + (center - dock_w) / 2.;
        self.rail.setFrame(rect(0., 0., rail, h));
        self.rail.setHidden(rail == 0.);
        self.header.setFrame(rect(rail, 0., center, header));
        self.scroll
            .setFrame(rect(rail, header, center, h - header - full - 42.));
        self.dock.setFrame(rect(dx, h - full - 31., dock_w, full));
        self.editor.setFrame(rect(10., 13., dock_w - 20., 44.));
        self.input.setFrameSize(NSSize::new(
            dock_w - 24.,
            self.input.frame().size.height.max(40.),
        ));
        self.placeholder.setFrame(rect(15., 13., dock_w - 30., 24.));
        self.modes.setFrame(rect(dx, h - 28., dock_w, 26.));
        self.jump
            .setFrame(rect(rail + center / 2. - 17., h - full - 81., 34., 34.));
        self.inspector.setFrame(rect(w - g, 0., g, h));
        self.inspector.setHidden(g == 0.);
        if rail > 0. {
            self.sidebar()
        }
        self.title();
        self.controls();
        self.conversation(false);
        if g > 0. {
            self.run_graph()
        }
        self.update_jump()
    }
    fn sidebar(&self) {
        let bounds = self.rail.bounds().size;
        let (w, h) = (bounds.width, bounds.height);
        for item in self.rail.subviews().to_vec() {
            if !std::ptr::eq(&*item, &*self.rail_scroll as &NSView)
                && !std::ptr::eq(&*item, &*self.search as &NSView)
            {
                item.removeFromSuperview()
            }
        }
        rule(&self.rail, rect(w - 1., 0., 1., h));
        hint(
            &button(
                &self.rail,
                rect(w - 45., 14., 32., 30.),
                Action::Sidebar,
                "",
                "sidebar.left",
                16.,
                MUTED,
            ),
            "Hide chats  ⌘B",
        );
        symbol(
            &self.rail,
            rect(19., 60., 38., 38.),
            "square.3.layers.3d",
            28.,
            ACCENT,
        );
        label(
            &self.rail,
            rect(66., 64., w - 77., 32.),
            "Harness²",
            23.,
            0.36,
            INK,
        );
        let new = outline(
            &self.rail,
            rect(12., 119., w - 24., 42.),
            Action::New,
            "New chat",
            "plus",
        );
        hint(&new, "New chat  ⌘N");
        self.search.setFrame(rect(12., 175., w - 24., 30.));
        label(
            &self.rail,
            rect(20., 228., w - 42., 22.),
            "Recent",
            13.,
            MED,
            MUTED,
        );
        self.rail_scroll.setFrame(rect(9., 255., w - 18., h - 318.));
        let settings = button(
            &self.rail,
            rect(8., h - 53., 111., 34.),
            Action::Settings,
            "Settings",
            "gearshape",
            14.,
            INK,
        );
        hint(&settings, "Settings  ⌘,");
        self.chats()
    }
    pub fn chats(&self) {
        clear(&self.list);
        let w = self.rail_scroll.contentSize().width;
        let mut y = 3.;
        for (i, c) in self.history.chats.iter().enumerate().rev() {
            if !self.filter.is_empty()
                && !c.title.to_lowercase().contains(&self.filter)
                && !c.turns.iter().any(|t| {
                    t.req.prompt.to_lowercase().contains(&self.filter)
                        || t.answer.to_lowercase().contains(&self.filter)
                })
            {
                continue;
            }
            let selected = Some(i) == self.selected;
            let row = panel(
                &self.list,
                rect(0., y, w, 39.),
                if selected { 0xdfdefb } else { 0xf1f2f7 },
                10.,
                None,
            );
            let active = self.active.as_ref().is_some_and(|a| a.chat == i);
            let name = button(
                &row,
                rect(9., 2., w - 39., 35.),
                Action::Open(i),
                &c.title,
                if active {
                    "ellipsis.circle"
                } else {
                    "bubble.left"
                },
                13.5,
                INK,
            );
            name.setAlignment(NSTextAlignment::Left);
            hint(&name, &c.title);
            hint(
                &button(
                    &row,
                    rect(w - 30., 5., 28., 29.),
                    Action::Manage(i),
                    "",
                    "ellipsis",
                    12.,
                    MUTED,
                ),
                "Rename or delete chat",
            );
            y += 43.;
        }
        if y == 3. {
            wrap(
                &self.list,
                rect(10., 4., w - 20., 50.),
                if self.filter.is_empty() {
                    "Your chats will appear here."
                } else {
                    "No matching chats."
                },
                13.,
                MUTED,
            );
            y += 48.;
        }
        self.list
            .setFrameSize(NSSize::new(w, y.max(self.rail_scroll.contentSize().height)))
    }
    fn title(&self) {
        clear(&self.header);
        let s = self.header.bounds().size;
        let x = if self.rail.isHidden() {
            hint(
                &button(
                    &self.header,
                    rect(85., (s.height - 32.) / 2., 31., 32.),
                    Action::Sidebar,
                    "",
                    "sidebar.left",
                    16.,
                    MUTED,
                ),
                "Show chats  ⌘B",
            );
            125.
        } else {
            21.
        };
        label(
            &self.header,
            rect(x, (s.height - 24.) / 2., s.width - x - 56., 24.),
            self.chat().map_or("New chat", |c| &c.title),
            18.,
            BOLD,
            INK,
        );
        hint(
            &button(
                &self.header,
                rect(s.width - 49., (s.height - 32.) / 2., 32., 32.),
                Action::Graph,
                "",
                "sidebar.right",
                16.,
                MUTED,
            ),
            "Toggle run graph  ⌘G",
        );
        rule(&self.header, rect(0., s.height - 1., s.width, 1.));
    }
    pub fn controls(&self) {
        let s = self.dock.bounds().size;
        let w = s.width;
        let p = self.prefs();
        for item in self.dock.subviews().to_vec() {
            if !std::ptr::eq(&*item, &*self.editor as &NSView)
                && !std::ptr::eq(&*item, &*self.placeholder as &NSView)
            {
                item.removeFromSuperview()
            }
        }
        self.placeholder.setStringValue(if self.selected.is_some() {
            ns_string!("Ask a follow-up…")
        } else {
            ns_string!("Ask Harness² anything…")
        });
        self.placeholder
            .setHidden(self.input.string().length() != 0);
        let small = s.height > 120.;
        let row = if small { 59. } else { s.height - 49. };
        let max_modes = if small { w - 20. } else { (w - 169.).min(455.) };
        let mut x = 9.;
        for (i, m) in MODES.iter().enumerate() {
            let width = max_modes * [0.241, 0.225, 0.25, 0.284][i];
            let active = p.mode == *m;
            let b = button(
                &self.dock,
                rect(x, row, width - 2., 34.),
                Action::Mode(i),
                name(m),
                symbol_for(m),
                if max_modes < 376. { 12. } else { 13. },
                if active { ACCENT } else { 0x434653 },
            );
            if active {
                style(&b, WASH, 17., None)
            }
            hint(
                &b,
                [
                    "Get a direct answer",
                    "Test general and task-specific instructions",
                    "Explain with examples",
                    "Show a diagram or time breakdown",
                ][i],
            );
            x += width;
        }
        let y = s.height - 49.;
        let cx = if small { 13. } else { w - 151. };
        let title = match p.provider.as_str() {
            "google" | "gemini" => "Gemini",
            "api" => "API",
            key => name(key),
        };
        let selector = button(
            &self.dock,
            rect(cx, y, 93., 34.),
            Action::Providers,
            title,
            "chevron.down",
            12.5,
            INK,
        );
        selector.setImagePosition(NSCellImagePosition::ImageRight);
        style(&selector, WHITE, 10., Some(BORDER));
        let index = self.provider_index();
        let account = self.accounts.get(index);
        let selected_model = p.models.get(&p.provider).filter(|m| !m.is_empty());
        let model = selected_model.map(|id| {
            account
                .and_then(|a| a.models.iter().find(|m| m.0 == *id))
                .map_or(id.as_str(), |m| m.1.as_str())
        });
        hint(
            &selector,
            &format!(
                "{} · {}",
                name(&p.provider),
                model.unwrap_or("Provider default")
            ),
        );
        let own = self
            .active
            .as_ref()
            .is_some_and(|a| Some(a.chat) == self.selected);
        let send = button(
            &self.dock,
            rect(w - 48., y - 1., 36., 36.),
            Action::Send,
            "",
            if own { "stop.fill" } else { "arrow.up" },
            if own { 13. } else { 18. },
            WHITE,
        );
        style(&send, if own { INK } else { ACCENT }, 18., None);
        hint(
            &send,
            if own {
                "Stop response"
            } else {
                "Send message  ↵"
            },
        );
        clear(&self.modes);
        let mut start = 0.;
        let mut label_text = String::new();
        if p.provider == "chatgpt"
            && self
                .accounts
                .get(index)
                .is_some_and(|a| a.profile.is_some())
        {
            button(
                &self.modes,
                rect(0., 1., 222., 23.),
                Action::Usage,
                "Using ChatGPT plan · Manage usage",
                "",
                11.,
                ACCENT,
            );
            start = 224.;
        } else if matches!(p.provider.as_str(), "google" | "gemini") {
            let caption = if p.provider == "google" {
                "Cloud project"
            } else {
                "API key"
            };
            button(
                &self.modes,
                rect(0., 1., 103., 23.),
                Action::ModelMenu,
                caption,
                "",
                11.,
                ACCENT,
            );
            start = 105.;
        }
        if let Some(label) = model
            && w - start > 291.
        {
            let width = (w - start - 164.).min(167.);
            let b = button(
                &self.modes,
                rect(start, 1., width, 23.),
                Action::ModelMenu,
                label,
                "",
                11.,
                ACCENT,
            );
            hint(&b, label);
            start += width + 1.;
        }
        let mut color = MUTED;
        if !self.error.is_empty() {
            label_text = self.error.clone();
            color = RED
        } else if !self.message.is_empty() {
            label_text = self.message.clone();
            color = ACCENT
        } else if let Some(a) = &self.active {
            if !own {
                button(
                    &self.modes,
                    rect(start, 0., w - start, 24.),
                    Action::Open(a.chat),
                    "Return to the running chat",
                    "arrow.right",
                    12.,
                    ACCENT,
                );
            } else {
                label_text = "Use Stop to end this run.".into()
            }
        } else if self
            .accounts
            .get(index)
            .is_some_and(|a| a.profile.is_none())
        {
            button(
                &self.modes,
                rect(start, 0., w - start, 24.),
                Action::Settings,
                &format!("Connect {} in Settings", name(&p.provider)),
                "arrow.up.right",
                12.,
                ACCENT,
            );
        } else if p.mode == "refine" {
            label_text = format!(
                "Refine usually uses {} calls",
                if p.k == 1 { 8 } else { p.k * 7 + 2 }
            );
            if w - start > 345. {
                label_text.push_str("   ·   Shift + Return for a new line")
            }
        } else {
            label_text = "Return to send   ·   Shift + Return for a new line".into()
        }
        if !label_text.is_empty() {
            let t = label(
                &self.modes,
                rect(start, 4., w - start, 18.),
                &label_text,
                11.5,
                REG,
                color,
            );
            center(&t);
            hint(&t, &label_text);
        }
    }

    fn start(&mut self, prompt_text: String, mode: &str, through: Option<usize>, consume: bool) {
        if self.busy() {
            self.flash("A request is already running.");
            return;
        }
        let prompt = prompt_text.trim();
        if prompt.is_empty() {
            self.window.makeFirstResponder(Some(&self.input));
            return;
        }
        if let Err(e) = engine::validate_message(prompt) {
            self.flash(&e);
            return;
        }
        if self.accounts.is_empty() {
            self.flash("Checking provider connections…");
            return;
        }
        if self.accounts[self.provider_index()].profile.is_none() {
            self.settings();
            return;
        }
        if self.prefs().provider == "chatgpt" && !self.prefs().welcomed {
            self.welcome();
            return;
        }
        let p = self.prefs();
        let req = Request {
            provider: p.provider.clone(),
            model: p.models.get(&p.provider).cloned().unwrap_or_default(),
            mode: mode.into(),
            prompt: prompt.into(),
            history: self.chat().map(|c| c.history(through)).unwrap_or_default(),
            strategy: p.strategy.clone(),
            k: if mode == "refine" { p.k } else { 1 },
        };
        let i = match self.selected {
            Some(i) => i,
            None => {
                self.history.draft.clear();
                let i = self.history.chats.len();
                self.history.chats.push(Chat::new(prompt));
                self.selected = Some(i);
                i
            }
        };
        if consume {
            self.input.setString(ns_string!(""));
            self.history.chats[i].draft.clear();
        }
        let turn = self.history.chats[i].turns.len();
        self.history.chats[i].turns.push(Turn::start(req.clone()));
        self.focus_turn(turn);
        self.serial += 1;
        let id = self.serial;
        let cancel = Arc::new(AtomicBool::new(false));
        self.active = Some(Run {
            chat: i,
            turn,
            id,
            cancel: cancel.clone(),
        });
        self.message.clear();
        self.dirty();
        self.save();
        let tx = self.tx.clone();
        self.workers.push(thread::spawn(move || {
            let output = tx.clone();
            let result = std::panic::catch_unwind(|| {
                engine::run(req, cancel, move |e| {
                    let _ = output.send(Update::Run(id, e));
                })
            });
            if result.is_err() {
                let _ = tx.send(Update::Run(
                    id,
                    Event::Error("The local run ended unexpectedly.".into()),
                ));
            }
        }));
        if mode == "refine" && self.root.bounds().size.width >= 870. {
            self.show_graph = true;
            if self.root.bounds().size.width < 1110. {
                self.show_rail = false
            }
        }
        self.resize();
        self.bottom();
        self.window.makeFirstResponder(Some(&self.input));
    }
    fn stop(&mut self) {
        if let Some(a) = self.active.take() {
            a.cancel.store(true, Ordering::Release);
            self.history.chats[a.chat].turns[a.turn].apply(Event::Error("Stopped by you.".into()));
            self.dirty();
            self.save();
        }
    }
    pub fn refresh_accounts(&mut self) {
        if self.refreshing {
            return;
        }
        self.refreshing = true;
        let tx = self.tx.clone();
        let cancel = self.closing.clone();
        self.background.push(thread::spawn(move || {
            let accounts = PROVIDERS
                .iter()
                .map(|&key| {
                    if key == "google" {
                        return match google::account() {
                            Some((project, models)) => Account {
                                profile: Some(project),
                                installed: true,
                                models: models.into_iter().map(|m| (m.clone(), m)).collect(),
                            },
                            None => Account {
                                installed: true,
                                ..Default::default()
                            },
                        };
                    }
                    let installed = providers::installed(key);
                    let profile = if installed {
                        providers::profile(key, &cancel)
                    } else {
                        None
                    };
                    let models = if key != "chatgpt" && profile.is_some() {
                        providers::models(key)
                            .unwrap_or_default()
                            .into_iter()
                            .map(|v| (v.clone(), v))
                            .collect()
                    } else {
                        Vec::new()
                    };
                    Account {
                        profile,
                        models,
                        installed,
                    }
                })
                .collect();
            let profiles = chatgpt::profiles();
            let _ = tx.send(Update::Accounts(accounts, profiles));
        }));
    }
    pub fn poll(&mut self) {
        self.workers.retain(|w| !w.is_finished());
        self.background.retain(|w| !w.is_finished());
        if self.exiting {
            return;
        }
        self.poll_dialog();
        let mut flow = false;
        let mut text = false;
        let mut done = false;
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Update::Run(id, e) => {
                    let Some(a) = &self.active else { continue };
                    if a.id != id {
                        continue;
                    }
                    let t = &mut self.history.chats[a.chat].turns[a.turn];
                    let stage = !matches!(e, Event::Delta(_));
                    t.apply(e);
                    if Some(a.chat) == self.selected {
                        text = true;
                        if self.turn == a.turn && stage {
                            flow = true
                        }
                    }
                    let ended = t.status != "running";
                    if stage {
                        self.dirty()
                    }
                    if ended {
                        self.active = None;
                        done = true;
                    }
                }
                Update::Accounts(accounts, profiles) => {
                    self.refreshing = false;
                    self.accounts = accounts;
                    self.profiles = profiles;
                    if self.history.chats.is_empty()
                        && !self.accounts[self.provider_index()].installed
                    {
                        let i = self
                            .accounts
                            .iter()
                            .position(|p| p.profile.is_some())
                            .unwrap_or(1);
                        self.history.preferences.provider = PROVIDERS[i].into();
                    }
                    self.controls();
                    if self.is_settings() {
                        self.settings()
                    }
                    if self.accounts[1].profile.is_some() {
                        let tx = self.tx.clone();
                        self.background.push(thread::spawn(move || {
                            if let Ok((id, models)) = chatgpt::model_catalog() {
                                let _ = tx.send(Update::Catalog(id, models));
                            }
                        }));
                    }
                }
                Update::Catalog(id, models) => {
                    if self.profiles.iter().any(|p| p.active && p.id == id)
                        && let Some(a) = self.accounts.get_mut(1)
                    {
                        a.models = models
                    }
                    self.controls()
                }
                Update::Models(i, result) => match result {
                    Ok(models) if !models.is_empty() => {
                        let n = models.len();
                        if let Some(a) = self.accounts.get_mut(i) {
                            a.models = models.into_iter().map(|m| (m.clone(), m)).collect();
                        }
                        self.flash(&format!(
                            "{n} models available in the {} menu.",
                            name(PROVIDERS[i])
                        ));
                    }
                    Ok(_) => self.notice("No models found", "Enter a model ID in Settings."),
                    Err(message) => self.notice("Could not load models", &message),
                },
                Update::Removed(i, result) => {
                    self.history.preferences.models.remove(PROVIDERS[i]);
                    self.dirty();
                    self.refresh_accounts();
                    match result {
                        Ok(()) => self.flash("Disconnected."),
                        Err(e) => self.notice("Check your connection", &e),
                    }
                }
                Update::Login(id, result) => {
                    let Some(a) = &self.auth else { continue };
                    if a.id != id {
                        continue;
                    }
                    let i = a.index;
                    self.auth = None;
                    self.close_sheet();
                    match result {
                        Ok(()) => {
                            self.history.preferences.provider = PROVIDERS[i].into();
                            self.history.preferences.models.remove(PROVIDERS[i]);
                            self.dirty();
                            if i == 1 && !self.prefs().welcomed {
                                self.welcome()
                            } else {
                                self.flash("Provider connected.")
                            }
                        }
                        Err(message) => self.notice("Connection failed", &message),
                    }
                    self.refresh_accounts();
                }
            }
        }
        if done {
            self.save();
            self.chats();
            self.controls()
        }
        if text {
            self.conversation(true)
        }
        if flow {
            self.run_graph()
        }
        if let Some(t) = self.current().filter(|t| t.status == "running") {
            let now = t.elapsed() / 1000;
            if now != self.last_tick {
                self.time.setStringValue(&ns(&duration(t.elapsed())));
                self.last_tick = now
            }
        }
        let empty = self.input.string().length() == 0;
        if self.placeholder.isHidden() == empty {
            self.placeholder.setHidden(!empty)
        }
        self.update_jump();
        let filter = self.search.stringValue().to_string().to_lowercase();
        if filter != self.filter {
            self.filter = filter;
            self.chats();
            scroll_y(&self.rail_scroll, 0.)
        }
        if !self.message.is_empty() && Instant::now() >= self.message_until {
            self.message.clear();
            self.controls()
        }
        if !self.saved && self.last_change.elapsed() > Duration::from_millis(500) {
            self.save()
        }
    }
    pub fn act(&mut self, action: Action) {
        use Action::*;
        match action {
            Quit => {
                if self.sheet.is_some() {
                    self.close_sheet()
                }
                if self.busy()
                    && !prompt(
                        "Quit Harness²?",
                        "The current request will stop. Saved conversations stay on this Mac.",
                        "Stop and Quit",
                    )
                {
                    return;
                }
                self.stop_and_save();
                self.exiting = true;
                self.flash("Waiting for the active request to stop…");
            }
            Import => {
                let mut count = 0;
                for c in crate::import::recent().into_iter().rev() {
                    if !self.history.chats.iter().any(|old| {
                        old.turns
                            .first()
                            .zip(c.turns.first())
                            .is_some_and(|(a, b)| {
                                a.start == b.start && a.req.prompt == b.req.prompt
                            })
                    }) {
                        self.history.chats.push(c);
                        count += 1;
                    }
                }
                self.chats();
                self.dirty();
                self.flash(&if count == 0 {
                    "No new completed CLI runs found.".to_owned()
                } else {
                    format!("Imported {count} completed runs.")
                });
            }
            Open(i) => self.open(Some(i)),
            New => self.open(None),
            Bottom => self.bottom(),
            Search => {
                self.show_rail = true;
                self.expanded = false;
                self.resize();
                self.window.makeFirstResponder(Some(&self.search));
            }
            Sidebar => {
                self.show_rail = !self.show_rail;
                self.expanded = false;
                self.resize()
            }
            Graph => {
                self.show_graph = self.inspector.isHidden();
                self.expanded = false;
                if self.show_graph && self.root.bounds().size.width < 1110. {
                    self.show_rail = false
                }
                self.resize()
            }
            Expand => {
                self.expanded = !self.expanded;
                self.resize()
            }
            Mode(i) => {
                self.history.preferences.mode = MODES[i].into();
                self.controls();
                self.dirty();
                if self.current().is_none() {
                    self.run_graph()
                }
                self.window.makeFirstResponder(Some(&self.input));
            }
            Example(i) => {
                let (_, m, text) = EXAMPLES[i];
                self.input.setString(&ns(text));
                self.act(Mode(m));
                self.input
                    .setSelectedRange(NSRange::new(self.input.string().length(), 0));
            }
            Send if self
                .active
                .as_ref()
                .is_some_and(|a| Some(a.chat) == self.selected) =>
            {
                self.stop();
                self.resize()
            }
            Send | Submit => {
                if self.active.is_none() {
                    self.start(
                        self.input.string().to_string(),
                        &self.prefs().mode.clone(),
                        None,
                        true,
                    )
                }
            }
            SelectRun(n) => {
                self.focus_turn(n);
                self.show_graph = true;
                if self.root.bounds().size.width < 1110. {
                    self.show_rail = false
                }
                self.resize();
            }
            Copy(n) => {
                if let Some(t) = self.chat().and_then(|c| c.turns.get(n)) {
                    copy(&t.copy_text());
                    self.flash("Copied to clipboard.")
                }
            }
            CopyStage(id) => {
                if let Some(t) = self.current() {
                    copy(t.text(&id));
                    self.close_sheet();
                    self.flash("Copied to clipboard.")
                }
            }
            Follow(n, m) => {
                let text = match m {
                    1 => {
                        "Improve the previous answer. Check its accuracy, fill gaps, and return the revised answer."
                    }
                    2 => "Explain the previous answer step by step, with a concrete example.",
                    _ => {
                        "Show the previous answer as a diagram. Preserve its facts, quantities, and units."
                    }
                };
                self.start(text.into(), MODES[m], Some(n), false)
            }
            Retry(n) => {
                if let Some(t) = self.chat().and_then(|c| c.turns.get(n)) {
                    self.start(t.req.prompt.clone(), &t.req.mode.clone(), Some(n), false)
                }
            }
            Steps(steps) => {
                self.steps = steps;
                self.run_graph();
                scroll_y(&self.info, 0.)
            }
            Round(n) => {
                self.round = n;
                self.step.clear();
                self.run_graph();
                scroll_y(&self.info, 0.)
            }
            Node(id) => {
                if self.step == id || self.steps {
                    self.inspect(&id)
                } else {
                    self.step = id;
                    self.steps = false;
                    self.run_graph();
                    scroll_y(&self.info, 0.)
                }
            }
            Inspect(id) => self.inspect(&id),
            Compare(id) => self.compare(&id),
            Usage => open_link("https://chatgpt.com/settings/usage"),
            Link(url) => open_link(url),
            SetModel(model) => {
                let key = self.prefs().provider.clone();
                self.history.preferences.models.insert(key, model);
                self.dirty();
                self.controls();
            }
            SetProvider(i) => {
                if self.is_settings() {
                    self.close_sheet()
                }
                self.history.preferences.provider = PROVIDERS[i].into();
                self.dirty();
                self.controls();
                if self.accounts.get(i).is_none_or(|p| p.profile.is_none()) {
                    self.settings()
                } else if i == 1 && !self.prefs().welcomed {
                    self.welcome()
                } else {
                    self.window.makeFirstResponder(Some(&self.input));
                }
            }
            Providers | ModelMenu => self.provider_menu(),
            Settings => self.settings(),
            ApplySettings => self.apply_settings(),
            Close => self.close_sheet(),
            Manage(i) => self.manage(i),
            Rename(i) => {
                self.rename(i);
                self.resize()
            }
            Delete(i) => {
                if self.active.is_some() {
                    self.notice(
                        "Finish the active run first",
                        "You can delete chats after the request ends.",
                    );
                    return;
                }
                self.close_sheet();
                if prompt(
                    "Delete this chat?",
                    "This removes the conversation and its drafts from the app. This action cannot be undone.",
                    "Delete chat",
                ) {
                    self.history.chats.remove(i);
                    if self.selected == Some(i) {
                        self.selected = None;
                        self.input.setString(&ns(&self.history.draft));
                        self.open(None)
                    } else if let Some(c) = self.selected
                        && c > i
                    {
                        self.selected = Some(c - 1)
                    }
                    self.dirty();
                    self.save();
                    self.resize()
                }
            }
            Refresh => {
                self.refresh_accounts();
                self.settings()
            }
            Discover => {
                if self.busy() || self.refreshing {
                    self.flash("Please wait for the current request to finish.");
                    return;
                }
                let i = self.provider_index();
                let tx = self.tx.clone();
                let cancel = self.closing.clone();
                self.flash("Loading available models…");
                self.workers.push(thread::spawn(move || {
                    let models = if i == GOOGLE {
                        google::discover_models(&cancel)
                    } else {
                        providers::discover_models(PROVIDERS[i])
                    };
                    let _ = tx.send(Update::Models(i, models));
                }))
            }
            GoogleClient => self.choose_google_client(),
            Connect(i) => self.connect(i),
            Configure(i) => self.configure(i),
            Remove(i) => self.remove(i),
            CancelAuth => {
                self.close_sheet();
                self.refresh_accounts();
            }
            AccountMenu => self.account_menu(),
            Account(id) => self.switch_account(&id),
            AddAccount => self.begin_login(1, true),
        }
    }
}
