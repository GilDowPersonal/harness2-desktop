use crate::{
    Action,
    desktop::{Auth, Desktop, Update},
    history::*,
    transcript::formatted,
    view::*,
};
use harness2_desktop::{chatgpt, google, providers};
use objc2::MainThreadOnly;
use objc2_app_kit::*;
use objc2_foundation::*;
use similar::{ChangeTag, TextDiff};
use std::{
    sync::{Arc, atomic::AtomicBool},
    thread,
    time::Duration,
};

pub struct Sheet {
    window: R<NSWindow>,
    body: R<Surface>,
    kind: &'static str,
    inputs: Vec<R<NSTextField>>,
    secure: Option<R<NSSecureTextField>>,
    pickers: Vec<R<NSPopUpButton>>,
    compare: Option<Comparison>,
}
struct Comparison {
    ids: Vec<String>,
    left: usize,
    right: usize,
    panel: R<Surface>,
}
fn primary(view: &NSView, bounds: NSRect, action: Action, title: &str) -> R<CommandButton> {
    let b = button(view, bounds, action, title, "", 14., WHITE);
    style(&b, ACCENT, 9., None);
    b
}
fn cap(parent: &NSView, x: f64, y: f64, w: f64, text: &str) {
    label(parent, rect(x, y, w, 19.), text, 13., MED, MUTED);
}
impl Sheet {
    fn new(kind: &'static str, title: &str, w: f64, h: f64) -> Self {
        let window = base_window(rect(0., 0., w, h), true);
        window.setTitle(&ns(title));
        let body = Surface::make(rect(0., 0., w, h));
        style(&body, WHITE, 0., None);
        window.setContentView(Some(&body));
        Self {
            window,
            body,
            kind,
            inputs: vec![],
            secure: None,
            pickers: vec![],
            compare: None,
        }
    }
    fn actions(&self, title: &str, action: Action) {
        let size = self.body.bounds().size;
        let (w, h) = (size.width, size.height);
        let b = outline(
            &self.body,
            rect(w - 251., h - 54., 88., 34.),
            Action::Close,
            "Cancel",
            "",
        );
        b.setKeyEquivalent(ns_string!("\u{1b}"));
        let confirm = primary(
            &self.body,
            rect(w - 150., h - 54., 128., 34.),
            action,
            title,
        );
        confirm.setKeyEquivalent(ns_string!("\r"));
    }
    fn done(&self) {
        let s = self.body.bounds().size;
        let close = primary(
            &self.body,
            rect(s.width - 121., s.height - 53., 100., 33.),
            Action::Close,
            "Done",
        );
        close.setKeyEquivalent(ns_string!("\u{1b}"));
    }
}
fn diff_parts(
    left: &str,
    right: &str,
) -> (R<NSMutableAttributedString>, R<NSMutableAttributedString>) {
    let (a, b) = (attributed("", 15., REG, INK), attributed("", 15., REG, INK));
    let diff = TextDiff::configure()
        .timeout(Duration::from_millis(100))
        .diff_words(left, right);
    for change in diff.iter_all_changes() {
        let tag = change.tag();
        let part = attributed(change.value(), 15., REG, INK);
        if tag != ChangeTag::Equal {
            let fill = if tag == ChangeTag::Insert {
                0xd6f6df
            } else {
                0xffe0e5
            };
            // SAFETY: The entire NSString range is valid, with an NSColor attribute value.
            unsafe {
                part.addAttribute_value_range(
                    NSBackgroundColorAttributeName,
                    &rgb(fill),
                    NSRange::new(0, part.length()),
                )
            }
        }
        if tag != ChangeTag::Insert {
            a.appendAttributedString(&part)
        }
        if tag != ChangeTag::Delete {
            b.appendAttributedString(&part)
        }
    }
    (a, b)
}
impl Desktop {
    fn present(&mut self, s: Sheet) {
        self.close_sheet();
        self.window.beginSheet_completionHandler(&s.window, None);
        if let Some(field) = s.inputs.first() {
            s.window.makeFirstResponder(Some(field));
        }
        self.sheet = Some(s);
    }
    pub fn close_sheet(&mut self) {
        if let Some(s) = self.sheet.take() {
            if s.kind == "sign-in"
                && let Some(job) = self.auth.take()
            {
                job.cancel.store(true, std::sync::atomic::Ordering::Release);
            }
            if let Some(f) = s.secure {
                f.setStringValue(ns_string!(""))
            }
            self.window.endSheet(&s.window);
            self.window.makeFirstResponder(Some(&self.input));
        }
    }
    pub fn is_settings(&self) -> bool {
        self.sheet.as_ref().is_some_and(|s| s.kind == "settings")
    }
    pub fn notice(&mut self, title: &str, msg: &str) {
        let s = Sheet::new("notice", title, 500., 228.);
        let v = &s.body;
        wrap(v, rect(24., 23., 452., 150.), msg, 15., INK);
        s.done();
        self.present(s)
    }
    pub fn welcome(&mut self) {
        let s = Sheet::new("welcome", "Using your ChatGPT plan", 495., 250.);
        let v = &s.body;
        wrap(
            v,
            rect(25., 21., 445., 131.),
            "Eligible requests from Harness² use your ChatGPT plan. Refine makes several requests for each answer.\n\nYou can review usage and change limits in ChatGPT settings. You can switch providers beside Send.",
            15.,
            INK,
        );
        button(
            v,
            rect(17., 197., 175., 32.),
            Action::Usage,
            "Manage usage",
            "arrow.up.right",
            14.,
            ACCENT,
        );
        s.done();
        self.history.preferences.welcomed = true;
        self.dirty();
        self.present(s)
    }
    pub fn settings(&mut self) {
        let h = (self.window.frame().size.height - 61.).clamp(482., 654.);
        let w = 553.;
        let mut s = Sheet::new("settings", "Settings", w, h);
        let (_, inner) = scroll(&s.body, rect(0., 0., w, h - 68.));
        let v = &inner;
        let x = 22.;
        let full = w - 2. * x;
        inner.setFrameSize(NSSize::new(w, 586.));
        label(v, rect(x, 15., 265., 25.), "Providers", 17., BOLD, INK);
        button(
            v,
            rect(w - 129., 10., 111., 31.),
            Action::Refresh,
            if self.refreshing {
                "Checking…"
            } else {
                "Refresh"
            },
            "arrow.clockwise",
            13.,
            ACCENT,
        );
        let mut y = 49.;
        for (i, key) in PROVIDERS.iter().enumerate() {
            let account = self.accounts.get(i);
            let signed = account.and_then(|a| a.profile.as_ref());
            let missing = account.is_some_and(|a| !a.installed);
            let status = if missing {
                "Client not installed"
            } else if let Some(text) = signed {
                text.as_str()
            } else if self.refreshing {
                "Checking…"
            } else if (2..=4).contains(&i) {
                "No API key"
            } else {
                "Signed out"
            };
            symbol(
                v,
                rect(x, y + 8., 15., 20.),
                "circle.fill",
                8.,
                if signed.is_some() { 0x31ae5c } else { 0xc6c8d3 },
            );
            label(
                v,
                rect(x + 24., y + 9., 108., 22.),
                name(key),
                14.,
                MED,
                INK,
            );
            let available = if i == 1 && signed.is_none() {
                176.
            } else {
                149.
            };
            let text = label(
                v,
                rect(x + 138., y + 10., full - 148. - available, 19.),
                status,
                12.5,
                REG,
                MUTED,
            );
            hint(&text, status);
            if i == GOOGLE {
                if signed.is_some() {
                    button(
                        v,
                        rect(w - 181., y + 3., 76., 29.),
                        Action::SetProvider(i),
                        "Use",
                        "",
                        13.,
                        ACCENT,
                    );
                    button(
                        v,
                        rect(w - 104., y + 3., 82., 29.),
                        Action::Remove(i),
                        "Sign out",
                        "",
                        12.5,
                        MUTED,
                    )
                    .setEnabled(!self.busy());
                } else {
                    let b = button(
                        v,
                        rect(w - 161., y + 3., 139., 29.),
                        Action::Connect(i),
                        "Connect Google…",
                        "",
                        12.5,
                        ACCENT,
                    );
                    style(&b, WHITE, 8., Some(BORDER));
                    b.setEnabled(!self.busy() && !self.refreshing);
                }
            } else if i == 0 && missing {
                button(
                    v,
                    rect(w - 147., y + 3., 125., 30.),
                    Action::Link("https://developers.openai.com/codex/cli/"),
                    "Get Codex",
                    "arrow.up.right",
                    13.,
                    ACCENT,
                );
            } else if i == 0 && signed.is_some() {
                button(
                    v,
                    rect(w - 153., y + 3., 129., 30.),
                    Action::SetProvider(0),
                    "Use Codex",
                    "",
                    13.,
                    ACCENT,
                );
            } else if i == 1 && (signed.is_some() || !self.profiles.is_empty()) {
                let a = button(
                    v,
                    rect(w - 189., y + 3., 95., 30.),
                    Action::AccountMenu,
                    "Account",
                    "chevron.down",
                    12.5,
                    ACCENT,
                );
                a.setEnabled(!self.busy());
                let b = button(
                    v,
                    rect(w - 93., y + 3., 73., 30.),
                    if signed.is_some() {
                        Action::Remove(i)
                    } else {
                        Action::Connect(i)
                    },
                    if signed.is_some() {
                        "Sign out"
                    } else {
                        "Sign in"
                    },
                    "",
                    12.5,
                    MUTED,
                );
                b.setEnabled(!self.busy());
            } else {
                let title = if i == 1 {
                    "Continue with ChatGPT"
                } else if i == 0 {
                    "Sign in"
                } else if signed.is_some() {
                    "Edit key"
                } else {
                    "Configure"
                };
                let btn_w = if i == 1 {
                    174.
                } else if signed.is_some() {
                    76.
                } else {
                    94.
                };
                let extra = if signed.is_some() { 77. } else { 0. };
                let b = button(
                    v,
                    rect(w - x - btn_w - extra, y + 3., btn_w, 29.),
                    Action::Connect(i),
                    title,
                    "",
                    12.5,
                    if i == 1 { WHITE } else { ACCENT },
                );
                style(&b, if i == 1 { INK } else { WHITE }, 8., Some(BORDER));
                b.setEnabled(!self.busy() && !self.refreshing);
                if signed.is_some() {
                    button(
                        v,
                        rect(w - x - 72., y + 3., 72., 29.),
                        Action::Remove(i),
                        "Remove",
                        "",
                        12.,
                        MUTED,
                    )
                    .setEnabled(!self.busy())
                }
            }
            rule(v, rect(x, y + 36., full, 1.));
            y += 37.;
        }
        y += 13.;
        wrap(
            v,
            rect(x, y, full, 55.),
            "ChatGPT and Codex have separate sign-ins. Claude uses an API key. Choose a key or your own Cloud project for Gemini. Usage goes to the account you select.",
            13.,
            MUTED,
        );
        y += 60.;
        let p = self.prefs();
        cap(v, x, y, 195., "Provider");
        cap(v, x + 205., y, 277., "Model ID override");
        let providers = PROVIDERS.map(|key| name(key).to_owned());
        let selector = select(
            v,
            rect(x - 2., y + 23., 193., 29.),
            &providers,
            self.provider_index(),
        );
        s.pickers.push(selector);
        let f = field(
            v,
            rect(x + 205., y + 22., full - 205., 27.),
            p.models.get(&p.provider).map(String::as_str).unwrap_or(""),
            "Provider default",
        );
        f.setTag(self.provider_index() as isize);
        s.inputs.push(f);
        y += 69.;
        cap(v, x, y, 195., "Refinement");
        cap(v, x + 205., y, 277., "Rounds");
        s.pickers.push(select(
            v,
            rect(x - 2., y + 22., 193., 29.),
            &["Parallel".into(), "Sequential".into()],
            usize::from(p.strategy == "sequential"),
        ));
        s.pickers.push(select(
            v,
            rect(x + 202., y + 22., full - 201., 29.),
            &["1  ·  Standard".into(), "2".into(), "3".into()],
            p.k.saturating_sub(1),
        ));
        y += 64.;
        wrap(
            v,
            rect(x, y, full, 48.),
            "Parallel tests independent alternatives. Sequential carries earlier results into later rounds. More rounds use more calls.",
            13.,
            MUTED,
        );
        y += 46.;
        wrap(
            v,
            rect(x, y, full, 53.),
            "Chats stay on this Mac. Each request sends the latest message and recent chat context to the provider you choose.",
            13.,
            MUTED,
        );
        rule(&s.body, rect(0., h - 68., w, 1.));
        s.actions("Save settings", Action::ApplySettings);
        self.present(s)
    }
    pub fn apply_settings(&mut self) {
        let Some(s) = self.sheet.as_ref().filter(|s| s.kind == "settings") else {
            return;
        };
        let Some(&provider) = PROVIDERS.get(s.pickers[0].indexOfSelectedItem() as usize) else {
            return;
        };
        let model = s.inputs[0].stringValue().to_string();
        let model = model.trim();
        if model.len() > 200 || model.starts_with('-') || model.chars().any(char::is_control) {
            self.notice("Check model ID","Use the model ID shown by your provider, or leave this field empty for its default.");
            return;
        }
        let p = &mut self.history.preferences;
        if s.inputs[0].tag() == s.pickers[0].indexOfSelectedItem() {
            p.models.insert(provider.into(), model.into());
        }
        p.provider = provider.into();
        p.strategy = if s.pickers[1].indexOfSelectedItem() == 1 {
            "sequential"
        } else {
            "parallel"
        }
        .into();
        p.k = (s.pickers[2].indexOfSelectedItem() + 1).clamp(1, 3) as usize;
        self.dirty();
        self.close_sheet();
        self.flash("Settings saved.");
        if self.prefs().provider == "chatgpt"
            && !self.prefs().welcomed
            && self.accounts.get(1).is_some_and(|a| a.profile.is_some())
        {
            self.welcome()
        }
    }
    pub fn provider_menu(&self) {
        let menu = NSMenu::new(mtm());
        for (i, provider) in PROVIDERS.iter().enumerate() {
            let suffix = if self.accounts.get(i).is_some_and(|a| a.profile.is_none()) {
                "  ·  Connect…"
            } else {
                ""
            };
            menu_action(
                &menu,
                Action::SetProvider(i),
                &format!("{}{}", name(provider), suffix),
                "",
            );
            if self.provider_index() == i
                && let Some(item) = menu.itemAtIndex(i as isize)
            {
                item.setState(1)
            }
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm()));
        let p = self.prefs();
        let current = p.models.get(&p.provider).map_or("", String::as_str);
        let mut items = vec![(String::new(), "Provider default".into())];
        if let Some(account) = self.accounts.get(self.provider_index()) {
            items.extend(account.models.iter().take(64).cloned());
        }
        if !current.is_empty() && !items.iter().any(|m| m.0 == current) {
            items.push((current.into(), current.into()))
        }
        for (id, label) in items {
            menu_action(&menu, Action::SetModel(id.clone()), &label, "");
            if id == current
                && let Some(item) = menu.itemAtIndex(menu.numberOfItems() - 1)
            {
                item.setState(1)
            }
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm()));
        if self.provider_index() >= 2
            && self
                .accounts
                .get(self.provider_index())
                .is_some_and(|a| a.profile.is_some())
        {
            menu_action(&menu, Action::Discover, "Refresh available models…", "");
        }
        menu_action(&menu, Action::Settings, "Provider settings…", "");
        let bounds = self.dock.bounds().size;
        menu.popUpMenuPositioningItem_atLocation_inView(
            None,
            NSPoint::new(
                if bounds.height > 120. {
                    8.
                } else {
                    bounds.width - 155.
                },
                bounds.height - 45.,
            ),
            Some(&self.dock),
        );
    }
    pub fn connect(&mut self, i: usize) {
        if self.busy() {
            return;
        }
        if i <= 1 {
            self.begin_login(i, false);
            return;
        }
        if i == GOOGLE {
            let s = Sheet::new("google", "Connect Gemini with Google", 500., 298.);
            let v = &s.body;
            label(
                v,
                rect(24., 20., 450., 24.),
                "Use your own Google Cloud project",
                17.,
                BOLD,
                INK,
            );
            wrap(
                v,
                rect(24., 56., 451., 137.),
                "Enable the Generative Language API and download a Desktop app OAuth client JSON from Google Auth Platform. Choose that file here to sign in with Google.\n\nGemini requests use your Cloud project’s quota and billing. You can also use an API key in the Gemini API row.",
                14.,
                INK,
            );
            button(
                v,
                rect(15., 180., 206., 33.),
                Action::Link("https://console.cloud.google.com/auth/clients"),
                "Google Auth Platform",
                "arrow.up.right",
                14.,
                ACCENT,
            );
            button(
                v,
                rect(239., 180., 144., 33.),
                Action::Link("https://aistudio.google.com/docs/oauth"),
                "Setup guide",
                "book",
                14.,
                ACCENT,
            );
            s.actions("Choose JSON…", Action::GoogleClient);
            self.present(s);
            return;
        }
        let custom = i == 4;
        let h = if custom || i == 2 { 414. } else { 338. };
        let mut s = Sheet::new(
            "connection",
            &format!("Connect {}", name(PROVIDERS[i])),
            486.,
            h,
        );
        let v = &s.body;
        let w = 438.;
        let mut y = 23.;
        if custom {
            cap(v, 24., y, w, "API base URL, including the version path");
            y += 23.;
            s.inputs
                .push(field(v, rect(24., y, w, 27.), "", "https://example.com/v1"));
            y += 43.;
            cap(v, 24., y, w, "Format");
            y += 22.;
            s.pickers.push(select(
                v,
                rect(22., y, w + 4., 30.),
                &["Chat Completions".into(), "Responses".into()],
                0,
            ));
            y += 42.;
        } else {
            let link = if i == 2 {
                "https://console.anthropic.com/settings/keys"
            } else {
                "https://aistudio.google.com/apikey"
            };
            button(
                v,
                rect(18., y - 3., 169., 31.),
                Action::Link(link),
                "Get your API key",
                "arrow.up.right",
                14.,
                ACCENT,
            );
            y += 43.;
        }
        if i == 2 {
            cap(v, 24., y, w, "Workspace ID  ·  Only for organization keys");
            y += 22.;
            s.inputs
                .push(field(v, rect(24., y, w, 27.), "", "wrkspc_…"));
            y += 41.;
        }
        cap(v, 24., y, w, "Model ID");
        y += 22.;
        let saved = self
            .accounts
            .get(i)
            .and_then(|a| a.profile.as_deref())
            .unwrap_or_default();
        s.inputs.push(field(
            v,
            rect(24., y, w, 27.),
            saved,
            "Model ID from your provider",
        ));
        y += 41.;
        cap(
            v,
            24.,
            y,
            w,
            if custom {
                "API key  ·  Optional for localhost"
            } else {
                "API key"
            },
        );
        y += 22.;
        let secure =
            NSSecureTextField::initWithFrame(NSSecureTextField::alloc(mtm()), rect(24., y, w, 27.));
        v.addSubview(&secure);
        s.secure = Some(secure);
        y += 45.;
        wrap(
            v,
            rect(24., y, w, 63.),
            "Credentials stay in your Mac’s Keychain. Saving replaces this provider’s connection. Remote servers must use HTTPS.",
            13.,
            MUTED,
        );
        s.actions("Save connection", Action::Configure(i));
        self.present(s)
    }
    pub fn configure(&mut self, i: usize) {
        if self.busy() {
            return;
        }
        let Some(s) = self.sheet.as_ref().filter(|v| v.kind == "connection") else {
            return;
        };
        let Some(secret) = &s.secure else { return };
        let base = if i == 4 {
            s.inputs[0].stringValue().to_string()
        } else {
            String::new()
        };
        let model = s.inputs.last().unwrap().stringValue().to_string();
        let key = secret.stringValue().to_string();
        secret.setStringValue(ns_string!(""));
        let format = if s
            .pickers
            .first()
            .is_some_and(|p| p.indexOfSelectedItem() == 1)
        {
            "responses"
        } else {
            "chat"
        };
        let workspace = if i == 2 {
            s.inputs[0].stringValue().to_string()
        } else {
            String::new()
        };
        match providers::configure(
            PROVIDERS[i],
            base.trim(),
            model.trim(),
            key.trim(),
            format,
            workspace.trim(),
        ) {
            Ok(()) => {
                self.history.preferences.models.remove(PROVIDERS[i]);
                self.history.preferences.provider = PROVIDERS[i].to_string();
                self.dirty();
                self.close_sheet();
                self.refresh_accounts();
                self.flash("Connection saved in Keychain.")
            }
            Err(e) => self.notice("Connection could not be saved", &e),
        }
    }
    pub fn choose_google_client(&mut self) {
        if self.busy() {
            return;
        }
        self.close_sheet();
        let panel = NSOpenPanel::openPanel(mtm());
        panel.setCanChooseFiles(true);
        panel.setCanChooseDirectories(false);
        panel.setAllowsMultipleSelection(false);
        panel.setMessage(Some(ns_string!(
            "Choose the Desktop client JSON you downloaded from Google Auth Platform."
        )));
        panel.setPrompt(Some(ns_string!("Choose")));
        if panel.runModal() != NSModalResponseOK {
            return;
        }
        let Some(path) = panel.URL().and_then(|url| url.path()) else {
            return;
        };
        match google::DesktopClient::read(std::path::Path::new(&path.to_string())) {
            Ok(client) => {
                if prompt(
                    &format!("Use project {}?", client.project_id),
                    "This project's quota and billing will apply to Gemini requests. Continue to Google to choose your account.",
                    "Continue",
                ) {
                    self.launch_login(GOOGLE, move |cancel| google::login(client, cancel))
                }
            }
            Err(e) => self.notice("Could not open the client file", &e),
        }
    }
    pub fn begin_login(&mut self, i: usize, new_account: bool) {
        self.launch_login(i, move |cancel| {
            if new_account {
                chatgpt::login_new(cancel)
            } else {
                providers::login(PROVIDERS[i], cancel)
            }
        })
    }
    fn launch_login(
        &mut self,
        i: usize,
        login: impl FnOnce(&AtomicBool) -> Result<(), String> + Send + 'static,
    ) {
        if self.busy() {
            return;
        }
        self.serial += 1;
        let id = self.serial;
        let cancel = Arc::new(AtomicBool::new(false));
        self.auth = Some(Auth {
            index: i,
            id,
            cancel: cancel.clone(),
        });
        let s = Sheet::new(
            "sign-in",
            &format!("Connect {}", name(PROVIDERS[i])),
            489.,
            186.,
        );
        wrap(
            &s.body,
            rect(23., 23., 443., 100.),
            "Complete sign-in in your browser, then return to Harness². You can cancel this request at any time.",
            15.,
            INK,
        );
        outline(
            &s.body,
            rect(354., 128., 110., 33.),
            Action::CancelAuth,
            "Cancel",
            "",
        )
        .setKeyEquivalent(ns_string!("\u{1b}"));
        self.present(s);
        let tx = self.tx.clone();
        self.workers.push(thread::spawn(move || {
            let result = login(&cancel);
            let _ = tx.send(Update::Login(id, result));
        }));
    }
    pub fn remove(&mut self, i: usize) {
        if self.busy() {
            return;
        }
        self.close_sheet();
        let message = if i == GOOGLE {
            "This removes the local connection and revokes the Google project's access. Other apps using this OAuth project may need to sign in again."
        } else {
            "Your chats stay on this Mac. You can reconnect this provider later."
        };
        if !prompt(
            &format!("Disconnect {}?", name(PROVIDERS[i])),
            message,
            "Disconnect",
        ) {
            return;
        }
        self.flash("Disconnecting…");
        let tx = self.tx.clone();
        self.workers.push(thread::spawn(move || {
            let result = if i == GOOGLE {
                google::logout()
            } else {
                providers::logout(PROVIDERS[i])
            };
            let _ = tx.send(Update::Removed(i, result));
        }));
    }
    pub fn account_menu(&self) {
        let Some(s) = &self.sheet else { return };
        let menu = NSMenu::new(mtm());
        for p in &self.profiles {
            let title = if p.connected {
                p.label.clone()
            } else {
                format!("{}  ·  Reconnect", p.label)
            };
            menu_action(&menu, Action::Account(p.id.clone()), &title, "");
            if p.active
                && let Some(item) = menu.itemAtIndex(menu.numberOfItems() - 1)
            {
                item.setState(1)
            }
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm()));
        menu_action(&menu, Action::AddAccount, "Add ChatGPT account…", "");
        menu.popUpMenuPositioningItem_atLocation_inView(
            None,
            NSPoint::new(323., 110.),
            Some(&s.body),
        );
    }
    pub fn switch_account(&mut self, id: &str) {
        if self.busy() {
            return;
        }
        let ready = self.profiles.iter().any(|p| p.id == id && p.connected);
        match chatgpt::select_profile(id) {
            Ok(()) => {
                self.close_sheet();
                self.history.preferences.models.remove("chatgpt");
                self.history.preferences.provider = "chatgpt".into();
                self.dirty();
                if ready {
                    self.refresh_accounts();
                    self.flash("ChatGPT account selected.")
                } else {
                    self.begin_login(1, false)
                }
            }
            Err(e) => self.notice("Could not switch accounts", &e),
        }
    }

    pub fn manage(&mut self, i: usize) {
        let Some(c) = self.history.chats.get(i) else {
            return;
        };
        let mut s = Sheet::new("rename", "Manage chat", 480., 162.);
        cap(&s.body, 22., 17., 420., "Chat title");
        s.inputs.push(field(
            &s.body,
            rect(22., 41., 436., 29.),
            &c.title,
            "Chat title",
        ));
        button(
            &s.body,
            rect(20., 107., 111., 34.),
            Action::Delete(i),
            "Delete chat",
            "trash",
            13.,
            RED,
        )
        .setEnabled(self.active.is_none());
        s.actions("Save", Action::Rename(i));
        self.present(s)
    }
    pub fn rename(&mut self, i: usize) {
        if let Some(f) = self.sheet.as_ref().and_then(|s| s.inputs.first()) {
            let text = f.stringValue().to_string();
            if text.trim().is_empty() {
                return;
            }
            self.history.chats[i].title = text.trim().chars().take(120).collect();
            self.close_sheet();
            self.dirty()
        }
    }
    pub fn inspect(&mut self, id: &str) {
        let Some(t) = self.current() else { return };
        let title = if id == "answer" {
            name(&t.req.mode)
        } else {
            stage_name(id)
        };
        let width = (self.window.frame().size.width - 110.).clamp(520., 790.);
        let height = (self.window.frame().size.height - 105.).clamp(364., 655.);
        let s = Sheet::new("stage", title, width, height);
        let w = width - 54.;
        let (_, content) = scroll(&s.body, rect(0., 0., width, height - 69.));
        let stage = t.find(id);
        let mut y = 19.;
        for (label_text, value) in [
            (
                if id == "experience" {
                    "Lesson"
                } else {
                    "Notes"
                },
                stage.map_or("", |s| &s.notes),
            ),
            ("Instructions", stage.map_or("", |s| &s.instruction)),
            (
                if id == "experience" {
                    "Evidence"
                } else {
                    "Result"
                },
                t.text(id),
            ),
        ] {
            if value.is_empty() {
                continue;
            }
            label(
                &content,
                rect(25., y, w, 21.),
                label_text,
                14.,
                BOLD,
                ACCENT,
            );
            y += 27.;
            y += rich(&content, 25., y, w, &formatted(value, 15.)) + 22.;
        }
        if y < 21. {
            label(
                &content,
                rect(24., y, w, 23.),
                "This step is still running.",
                14.,
                REG,
                MUTED,
            );
        }
        content.setFrameSize(NSSize::new(width, y.max(height - 69.)));
        if !t.text(id).is_empty() {
            outline(
                &s.body,
                rect(21., height - 54., 148., 33.),
                Action::CopyStage(id.into()),
                "Copy result",
                "doc.on.doc",
            );
        }
        s.done();
        self.present(s)
    }
    pub fn compare(&mut self, id: &str) {
        let Some(t) = self.current() else { return };
        let mut ids = t
            .stages
            .iter()
            .filter(|v| v.s.phase == "answer" && !v.s.text.is_empty())
            .map(|v| v.s.id.clone())
            .collect::<Vec<_>>();
        if t.status == "done" {
            ids.push("final".into())
        }
        if ids.len() < 2 {
            return;
        }
        let left = ids
            .iter()
            .position(|v| {
                *v == format!(
                    "base{}",
                    if self.round > 0 {
                        self.round
                    } else {
                        t.current_round()
                    }
                )
            })
            .unwrap_or(0);
        let right = ids.iter().position(|v| v == id).unwrap_or(ids.len() - 1);
        let titles = ids
            .iter()
            .map(|id| {
                let title = stage_name(id);
                if t.req.k > 1 && id != "final" {
                    format!("{title} {}", round_for(id))
                } else {
                    title.to_owned()
                }
            })
            .collect::<Vec<_>>();
        let width = (self.window.frame().size.width - 88.).clamp(664., 1110.);
        let height = (self.window.frame().size.height - 105.).clamp(376., 725.);
        let mut s = Sheet::new("compare", "Compare drafts", width, height);
        for (i, index) in [left, right].into_iter().enumerate() {
            let x = 16. + (width / 2.) * i as f64;
            s.pickers.push(select(
                &s.body,
                rect(x, 15., width / 2. - 32., 30.),
                &titles,
                index,
            ));
            label(
                &s.body,
                rect(x + 3., 52., width / 2. - 48., 20.),
                if i == 0 { "Removed text" } else { "Added text" },
                13.,
                MED,
                if i == 0 { RED } else { GREEN },
            );
        }
        let area = panel(
            &s.body,
            rect(12., 80., width - 24., height - 145.),
            WHITE,
            0.,
            None,
        );
        s.compare = Some(Comparison {
            ids,
            left,
            right,
            panel: area,
        });
        s.done();
        self.present(s);
        self.change_comparison();
    }
    pub fn poll_dialog(&mut self) {
        let Some(s) = self.sheet.as_mut() else { return };
        if let Some(c) = &s.compare {
            if s.pickers[0].indexOfSelectedItem() as usize != c.left
                || s.pickers[1].indexOfSelectedItem() as usize != c.right
            {
                self.change_comparison();
            }
        } else if s.kind == "settings" {
            let index = s.pickers[0].indexOfSelectedItem().max(0) as usize;
            if s.inputs[0].tag() != index as isize {
                s.inputs[0].setTag(index as isize);
                s.inputs[0].setStringValue(&ns(self
                    .history
                    .preferences
                    .models
                    .get(PROVIDERS[index])
                    .map_or("", String::as_str)));
            }
        }
    }
    pub fn change_comparison(&mut self) {
        let Some(s) = self.sheet.as_mut() else { return };
        let Some(c) = s.compare.as_mut() else { return };
        c.left = s.pickers[0].indexOfSelectedItem() as usize;
        c.right = s.pickers[1].indexOfSelectedItem() as usize;
        let Some(t) = self
            .selected
            .and_then(|i| self.history.chats[i].turns.get(self.turn))
        else {
            return;
        };
        let (Some(a), Some(b)) = (c.ids.get(c.left), c.ids.get(c.right)) else {
            return;
        };
        let (left, right) = diff_parts(t.text(a), t.text(b));
        clear(&c.panel);
        let size = c.panel.bounds().size;
        for (i, text) in [left, right].iter().enumerate() {
            let w = size.width / 2. - 12.;
            let side = panel(
                &c.panel,
                rect(5. + (size.width / 2.) * i as f64, 0., w, size.height),
                WHITE,
                11.,
                Some(BORDER),
            );
            let (_, body) = scroll(&side, rect(4., 6., w - 8., size.height - 12.));
            let height = rich(&body, 11., 9., w - 31., text);
            body.setFrameSize(NSSize::new(w - 8., (height + 22.).max(size.height - 12.)));
        }
    }
}
