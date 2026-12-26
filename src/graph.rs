use crate::{Action, desktop::Desktop, history::*, view::*};
use objc2_app_kit::*;
use objc2_foundation::{NSPoint, NSSize};

fn stage_state<'a>(turn: Option<&'a Turn>, id: &str) -> &'a str {
    let Some(t) = turn else { return "preview" };
    match id {
        "prompt" => "done",
        "final"
            if t.status == "running"
                && t.find("select").is_none()
                && t.find("experience").is_none() =>
        {
            "pending"
        }
        "final" => &t.status,
        _ => match t.find(id) {
            Some(s) if s.phase == "edit" && s.status == "done" => {
                if t.status == "running" {
                    "running"
                } else {
                    "stopped"
                }
            }
            Some(s) => &s.status,
            None => "pending",
        },
    }
}
fn stage_icon(id: &str) -> &'static str {
    match id.trim_end_matches(|c: char| c.is_ascii_digit()) {
        "base" => "doc",
        "inv" => "square.3.layers.3d",
        "dom" => "scope",
        "agg" | "c" => "point.3.connected.trianglepath.dotted",
        "prompt" => "bubble.left",
        "experience" => "lightbulb",
        "select" => "checkmark.circle",
        _ => "sparkle",
    }
}
fn mark(status: &str) -> (&'static str, Color) {
    match status {
        "done" => ("checkmark.circle.fill", 0x30ac54),
        "running" => ("ellipsis.circle.fill", ACCENT),
        "error" => ("exclamationmark.circle.fill", RED),
        "stopped" => ("stop.circle", MUTED),
        _ => ("circle", 0xc5c8d7),
    }
}
fn display(id: &str, t: Option<&Turn>, mode: &str) -> String {
    if id == "answer" {
        return name(mode).into();
    }
    let n = stage_name(id);
    if t.is_some_and(|v| v.req.k > 1) && id.ends_with(|c: char| c.is_ascii_digit()) {
        format!("{n} {}", round_for(id))
    } else {
        n.into()
    }
}
fn edge_color(t: Option<&Turn>, id: &str) -> Color {
    match stage_state(t, id) {
        "pending" | "stopped" => 0xc8cbdd,
        "error" => RED,
        _ => 0x736df1,
    }
}
impl Desktop {
    pub fn run_graph(&self) {
        if self.inspector.isHidden() {
            return;
        }
        let parent = &self.inspector;
        let (w, h) = (parent.bounds().size.width, parent.bounds().size.height);
        let head = self.header.frame().size.height;
        let detail_height = (h * if self.expanded { 0.36 } else { 0.315 }).clamp(201., 351.);
        let tabs_h = if h < 661. { 39. } else { 45. };
        for view in parent.subviews().to_vec() {
            if [
                &*self.tabs as &NSView,
                &*self.graph as &NSView,
                &*self.info as &NSView,
                &*self.time as &NSView,
            ]
            .iter()
            .all(|v| !std::ptr::eq(*v, &*view))
            {
                view.removeFromSuperview()
            }
        }
        let t = self.current();
        let mode = t.map_or(self.prefs().mode.as_str(), |v| &v.req.mode);
        let k = t.map_or(1, |t| t.req.k);
        let n = if self.round != 0 {
            self.round
        } else {
            t.map_or(1, Turn::current_round)
        };
        let selected = if !self.step.is_empty() {
            self.step.as_str()
        } else if mode == "refine" {
            "final"
        } else {
            "answer"
        };
        rule(parent, rect(0., 0., 1., h));
        rule(parent, rect(1., head - 1., w - 1., 1.));
        label(
            parent,
            rect(19., (head - 24.) / 2., w - 82., 25.),
            "Run graph",
            18.,
            BOLD,
            INK,
        );
        let expand_icon = if self.expanded {
            "arrow.down.right.and.arrow.up.left"
        } else {
            "arrow.up.left.and.arrow.down.right"
        };
        hint(
            &button(
                parent,
                rect(w - 46., (head - 32.) / 2., 33., 32.),
                Action::Expand,
                "",
                expand_icon,
                15.,
                MUTED,
            ),
            if self.expanded {
                "Restore graph size"
            } else {
                "Expand graph"
            },
        );
        if k > 1 {
            for i in 1..=k.min(3) {
                let item = button(
                    parent,
                    rect(
                        w - 50. - (k.min(3) - i + 1) as f64 * 30.,
                        (head - 27.) / 2.,
                        26.,
                        27.,
                    ),
                    Action::Round(i),
                    &i.to_string(),
                    "",
                    12.,
                    if n == i { ACCENT } else { MUTED },
                );
                if i == n {
                    style(&item, WASH, 8., None)
                }
                hint(&item, &format!("Inspect round {i}"));
            }
        }
        let gh = h - detail_height - head;
        self.graph.setFrame(rect(1., head, w - 1., gh));
        clear(&self.graph);
        let cx = ((w - 1.) / 2.).round();
        let bw = (w * 0.45).clamp(155., 198.);
        let nh = (gh * 0.103).clamp(37., 51.);
        let mut wires = Vec::new();
        let node = |id: &str, x: f64, y: f64, width: f64| {
            let status = stage_state(t, id);
            let focus = id == selected && t.is_some() && status != "pending";
            let strong = focus || status == "running";
            let fill = if focus {
                0xeceaff
            } else if id == "final" || id == "answer" {
                0xf7f6ff
            } else {
                WHITE
            };
            let border = match status {
                "error" => RED,
                _ if strong => 0x716af0,
                _ if id == "final" || id == "answer" => 0xadabea,
                _ => 0xc2c5d3,
            };
            let row = panel(
                &self.graph,
                rect(x - width / 2., y - nh / 2., width, nh),
                fill,
                11.,
                Some(border),
            );
            shadow(&row, 0.06, 2.);
            let ic = if id == "answer" {
                symbol_for(mode)
            } else {
                stage_icon(id)
            };
            let compact = width < 174.;
            let text = if id == "answer" {
                name(mode)
            } else {
                stage_name(id)
            };
            let has_data = t.is_some() && !matches!(status, "pending" | "preview");
            let inner = button(
                &row,
                rect(1., 1., width - 2., nh - 2.),
                Action::Node(id.into()),
                "",
                "",
                13.,
                INK,
            );
            inner.setEnabled(has_data);
            hint(&inner, &format!("{} · {status}", display(id, t, mode)));
            let left = if compact { 7. } else { 13. };
            let icon_size = if compact { 14. } else { 17. };
            symbol(
                &row,
                rect(left, (nh - 23.) / 2., 20., 23.),
                ic,
                icon_size,
                if status == "pending" {
                    0x9091b4
                } else {
                    ACCENT
                },
            );
            let (indicator, tint) = mark(status);
            symbol(
                &row,
                rect(width - left - 18., (nh - 21.) / 2., 18., 21.),
                indicator,
                if compact { 12. } else { 14. },
                tint,
            );
            let title = label(
                &row,
                rect(left + 23., (nh - 18.) / 2., width - 2. * left - 43., 21.),
                text,
                if compact { 12. } else { 14. },
                MED,
                if status == "pending" { MUTED } else { INK },
            );
            center(&title);
            // A transparent control sits above the labels and icons, covering the entire node.
            inner.removeFromSuperview();
            row.addSubview(&inner);
        };
        let mut wire = |a: (f64, f64), b: (f64, f64), id: &str| {
            wires.push(Wire {
                src: NSPoint::new(a.0, a.1 + nh / 2. - 1.),
                dst: NSPoint::new(b.0, b.1 - nh / 2. - 2.),
                color: edge_color(t, id),
            });
        };
        if mode == "refine" {
            let (base, general, domain) =
                (format!("base{n}"), format!("inv{n}"), format!("dom{n}"));
            let agg = if t.is_some_and(|v| v.req.strategy == "sequential") {
                format!("c{n}")
            } else {
                format!("agg{n}")
            };
            let branch = (w * 0.423).clamp(135., 195.);
            let dx = (w * 0.246).min(138.);
            let (a, b, c, d) = (gh * 0.135, gh * 0.386, gh * 0.64, gh * 0.867);
            wire((cx, a), (cx - dx, b), &general);
            wire((cx, a), (cx + dx, b), &domain);
            wire((cx - dx, b), (cx, c), &agg);
            wire((cx + dx, b), (cx, c), &agg);
            wire((cx, c), (cx, d), "final");
            node(&base, cx, a, bw);
            node(&general, cx - dx, b, branch);
            node(&domain, cx + dx, b, branch + 5.);
            node(&agg, cx, c, bw);
            node("final", cx, d, bw + 17.);
        } else {
            wire((cx, gh * 0.315), (cx, gh * 0.675), "answer");
            let single = (bw + 20.).max(196.);
            node("prompt", cx, gh * 0.315, single);
            node("answer", cx, gh * 0.675, single);
        }
        self.graph.plot(wires);
        let panels = h - detail_height;
        clear(&self.tabs);
        self.tabs.setFrame(rect(1., panels, w - 1., tabs_h));
        rule(&self.tabs, rect(0., 0., w - 1., 1.));
        rule(&self.tabs, rect(14., tabs_h - 1., w - 29., 1.));
        for (i, (title, flag)) in [("Changes", false), ("Steps", true)].iter().enumerate() {
            let active = self.steps == *flag;
            let x = 13. + i as f64 * 90.;
            button(
                &self.tabs,
                rect(x, 1., 88., tabs_h - 3.),
                Action::Steps(*flag),
                title,
                "",
                14.,
                if active { ACCENT } else { MUTED },
            );
            if active {
                panel(
                    &self.tabs,
                    rect(x + 3., tabs_h - 2., 82., 2.),
                    ACCENT,
                    1.,
                    None,
                );
            }
        }
        self.time
            .setFrame(rect(w - 111., panels + (tabs_h - 16.) / 2., 90., 19.));
        self.time.setStringValue(&ns(&t
            .filter(|t| t.start > 0 && t.end != t.start)
            .map(|t| duration(t.elapsed()))
            .unwrap_or_default()));
        self.info
            .setFrame(rect(1., panels + tabs_h, w - 1., detail_height - tabs_h));
        self.graph_details(t, mode, selected, n)
    }
    fn graph_details(&self, t: Option<&Turn>, mode: &str, id: &str, n: usize) {
        let v = &self.detail;
        let size = self.info.contentSize();
        let x = 19.;
        let w = size.width - 2. * x;
        let mut y = 16.;
        let offset = self.info.documentVisibleRect().origin.y;
        clear(v);
        let done = |y: f64| {
            v.setFrameSize(NSSize::new(size.width, (y + 18.).max(size.height)));
            scroll_y(&self.info, offset)
        };
        let Some(t) = t else {
            label(
                v,
                rect(x, y, w, 22.),
                &format!("{}  ·  Preview", name(mode)),
                15.,
                BOLD,
                INK,
            );
            let text = match mode {
                "refine" => {
                    "Harness² writes a draft, tests two approaches, then combines them. Select a step during a run to inspect its answer and instructions."
                }
                "explain" => "Get a step-by-step explanation with examples.",
                "visualize" => "Turn a message into connected steps or a proportional chart.",
                _ => "Get a direct response in one pass.",
            };
            y += 30.;
            y += wrap(v, rect(x, y, w, 50.), text, 14., MUTED);
            done(y);
            return;
        };
        if self.steps {
            y = 6.;
            for stage in &t.stages {
                let s = &stage.s;
                let (ic, c) = mark(stage_state(Some(t), &s.id));
                symbol(v, rect(x, y + 7., 20., 21.), ic, 14., c);
                let title = display(&s.id, Some(t), mode);
                let b = button(
                    v,
                    rect(x + 26., y, w - 97., 35.),
                    Action::Inspect(s.id.clone()),
                    &title,
                    "",
                    13.5,
                    INK,
                );
                b.setAlignment(NSTextAlignment::Left);
                if stage.start > 0 && stage.end != stage.start {
                    let end = if stage.end == 0 { time_ms() } else { stage.end };
                    label(
                        v,
                        rect(x + w - 84., y + 9., 63., 18.),
                        &duration(end.saturating_sub(stage.start)),
                        12.,
                        REG,
                        MUTED,
                    )
                    .setAlignment(NSTextAlignment::Right);
                }
                hint(
                    &button(
                        v,
                        rect(x + w - 19., y + 3., 21., 29.),
                        Action::Inspect(s.id.clone()),
                        "",
                        "chevron.right",
                        11.,
                        MUTED,
                    ),
                    &format!("Inspect {title}"),
                );
                y += 36.;
                rule(v, rect(x, y, w, 1.));
            }
            if t.stages.is_empty() {
                y += wrap(
                    v,
                    rect(x, y, w, 60.),
                    "Waiting for the first step…",
                    14.,
                    MUTED,
                )
            }
            if t.req.k > 1 {
                y += 15.;
                let extra = if t.req.strategy == "parallel" {
                    "Synthesis draws from all candidates."
                } else {
                    "Each round uses the previous results."
                };
                y += wrap(v, rect(x, y, w, 60.), extra, 13., MUTED);
            }
            done(y);
            return;
        }
        let final_view = matches!(id, "answer" | "final");
        let s = t.find(id);
        let status = if final_view {
            t.status.as_str()
        } else {
            stage_state(Some(t), id)
        };
        let badge = match status {
            "running" => "Running",
            "done" => "Completed",
            "stopped" => "Stopped",
            "error" => "Failed",
            _ => "Pending",
        };
        let (bg, fg) = match status {
            "done" => (0xe2f8e9, GREEN),
            "error" => (0xffeff1, RED),
            "running" => (WASH, ACCENT),
            _ => (LIGHT, MUTED),
        };
        let b = panel(v, rect(x, y, 106., 28.), bg, 14., None);
        let (ic, color) = mark(status);
        symbol(&b, rect(8., 5., 17., 18.), ic, 13., color);
        label(&b, rect(29., 6., 75., 18.), badge, 12., MED, fg);
        if !final_view {
            label(
                v,
                rect(x + 116., y + 4., w - 115., 21.),
                &display(id, Some(t), mode),
                14.,
                BOLD,
                INK,
            );
        }
        y += 39.;
        let body = if !final_view {
            s.map_or(String::new(), |s| s.notes.clone())
        } else if status == "running" {
            t.progress()
        } else if status != "done" {
            t.error.clone()
        } else if mode == "refine" {
            t.find("experience")
                .filter(|s| !s.notes.is_empty() && s.status == "done")
                .or_else(|| t.find("select"))
                .map(|v| v.notes.clone())
                .filter(|v| !v.is_empty())
                .unwrap_or("Selected the final answer.".into())
        } else if let Some(d) = &t.diagram {
            format!("Rendered {} steps.", d.steps.len())
        } else if mode == "visualize" {
            "The provider returned text. No diagram was available.".into()
        } else {
            format!("One response from {}.", name(&t.req.provider))
        };
        let tall = body.chars().count() > 140;
        if !body.is_empty() && !tall {
            y += wrap(v, rect(x, y, w, 30.), &body, 14., INK) + 14.
        }
        if !final_view {
            outline(
                v,
                rect(x, y, w, 37.),
                Action::Inspect(id.into()),
                "View result and instructions",
                "doc.text",
            );
            y += 46.;
        }
        if mode == "refine"
            && !id.starts_with("base")
            && !t.text(&format!("base{n}")).is_empty()
            && !t.text(id).is_empty()
        {
            outline(
                v,
                rect(x, y, w, 38.),
                Action::Compare(id.into()),
                "Compare drafts",
                "square.split.2x1",
            );
            y += 48.;
        }
        if tall {
            y += wrap(v, rect(x, y, w, 120.), &body, 14., INK) + 8.
        }
        if final_view && mode == "refine" && t.find("experience").is_some() {
            button(
                v,
                rect(x - 4., y, 144., 28.),
                Action::Inspect("experience".into()),
                "Read reflection",
                "lightbulb",
                13.,
                ACCENT,
            );
            y += 30.;
        } else if final_view && mode != "refine" && t.status == "done" {
            outline(
                v,
                rect(x, y, w, 37.),
                Action::Follow(self.turn, 1),
                "Refine this answer",
                "slider.horizontal.3",
            );
            y += 45.;
        }
        done(y)
    }
}
