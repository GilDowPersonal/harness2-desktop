//! Small AppKit building blocks. All AppKit state stays on the main thread.
use crate::{Action, enqueue};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send, rc::Retained, sel};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::RefCell;

pub type R<T> = Retained<T>;
pub type Color = u32;
pub const INK: Color = 0x191a23;
pub const MUTED: Color = 0x656978;
pub const LIGHT: Color = 0xf4f5f9;
pub const BORDER: Color = 0xd5d8e3;
pub const RULE: Color = 0xe3e5ec;
pub const ACCENT: Color = 0x514ae1;
pub const WASH: Color = 0xeeedff;
pub const GREEN: Color = 0x167c43;
pub const RED: Color = 0xb32f42;
pub const WHITE: Color = 0xffffff;
pub const REG: f64 = 0.;
pub const MED: f64 = 0.12;
pub const BOLD: f64 = 0.28;

pub fn mtm() -> MainThreadMarker {
    MainThreadMarker::new().expect("AppKit main thread")
}
pub fn ns(text: &str) -> R<NSString> {
    NSString::from_str(text)
}
pub fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(x.round(), y.round()),
        NSSize::new(w.max(1.).round(), h.max(1.).round()),
    )
}
pub fn rgb(c: Color) -> R<NSColor> {
    rgba(c, 1.)
}
pub fn rgba(c: Color, a: f64) -> R<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(
        (c >> 16) as f64 / 255.,
        ((c >> 8) & 255) as f64 / 255.,
        (c & 255) as f64 / 255.,
        a,
    )
}
pub fn font(size: f64, weight: f64) -> R<NSFont> {
    NSFont::systemFontOfSize_weight(size, weight)
}
pub fn style(view: &NSView, fill: Color, radius: f64, border: Option<Color>) {
    view.setWantsLayer(true);
    if let Some(layer) = view.layer() {
        layer.setCornerRadius(radius);
        layer.setBackgroundColor(Some(&rgb(fill).CGColor()));
        layer.setBorderWidth(if border.is_some() { 1. } else { 0. });
        if let Some(c) = border {
            layer.setBorderColor(Some(&rgb(c).CGColor()))
        }
    }
}
pub fn shadow(view: &NSView, opacity: f32, blur: f64) {
    view.setWantsLayer(true);
    if let Some(l) = view.layer() {
        l.setMasksToBounds(false);
        l.setShadowColor(Some(&rgb(0x272942).CGColor()));
        l.setShadowOffset(NSSize::new(0., -2.));
        l.setShadowRadius(blur);
        l.setShadowOpacity(opacity);
    }
}
pub fn clear(view: &NSView) {
    view.setSubviews(&NSArray::new())
}

pub struct Wire {
    pub src: NSPoint,
    pub dst: NSPoint,
    pub color: Color,
}
#[derive(Default)]
pub struct Plot {
    pub wires: Vec<Wire>,
    pub dots: bool,
}

define_class!(
    // SAFETY: This view and its drawing state never leave the AppKit main thread.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RefCell<Plot>]
    pub struct Surface;

    impl Surface {
        #[unsafe(method(isFlipped))]
        fn flipped(&self)->bool {true}

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self,dirty:NSRect){
            // SAFETY: Standard NSView drawing callback with the supplied dirty rect.
            unsafe {let _:()=msg_send![super(self),drawRect: dirty];}
            let plot=self.ivars().borrow();
            if plot.dots {
                let size=self.bounds().size;
                let path=NSBezierPath::bezierPath();
                for x in (11..size.width as i32).step_by(16){
                    for y in (10..size.height as i32).step_by(16){
                        path.appendBezierPathWithOvalInRect(NSRect::new(NSPoint::new(x as f64,y as f64),NSSize::new(1.55,1.55)));
                    }
                }
                rgb(0xd0d3e3).setFill();path.fill();
            }
            for wire in &plot.wires {
                let (a,b)=(wire.src,wire.dst);
                let path=NSBezierPath::bezierPath();
                path.moveToPoint(a);
                let tip=NSPoint::new(b.x,b.y-6.);
                let span=(tip.y-a.y)*0.91;
                path.curveToPoint_controlPoint1_controlPoint2(tip,NSPoint::new(a.x,a.y+span),NSPoint::new(b.x,tip.y-span));
                path.setLineWidth(1.6);rgb(wire.color).setStroke();path.stroke();
                let arrow=NSBezierPath::bezierPath();
                arrow.moveToPoint(b);arrow.lineToPoint(NSPoint::new(b.x-4.,b.y-7.));
                arrow.lineToPoint(NSPoint::new(b.x+4.,b.y-7.));arrow.closePath();
                rgb(wire.color).setFill();arrow.fill();
            }
        }
    }
);
impl Surface {
    pub fn make(bounds: NSRect) -> R<Self> {
        let obj = Self::alloc(mtm()).set_ivars(RefCell::new(Plot::default()));
        // SAFETY: NSView's designated initializer, called on the main thread.
        unsafe { msg_send![super(obj),initWithFrame:bounds] }
    }
    pub fn plot(&self, wires: Vec<Wire>) {
        self.ivars().replace(Plot { wires, dots: true });
        self.setNeedsDisplay(true);
    }
}
pub fn panel(
    parent: &NSView,
    bounds: NSRect,
    fill: Color,
    radius: f64,
    border: Option<Color>,
) -> R<Surface> {
    let v = Surface::make(bounds);
    parent.addSubview(&v);
    style(&v, fill, radius, border);
    v
}
pub fn rule(parent: &NSView, bounds: NSRect) {
    panel(parent, bounds, RULE, 0., None);
}
pub fn label(
    parent: &NSView,
    bounds: NSRect,
    text: &str,
    size: f64,
    weight: f64,
    color: Color,
) -> R<NSTextField> {
    let field = NSTextField::labelWithString(&ns(text), mtm());
    field.setTextColor(Some(&rgb(color)));
    field.setFont(Some(&font(size, weight)));
    field.setFrame(bounds);
    field.setMaximumNumberOfLines(1);
    field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    parent.addSubview(&field);
    field
}
pub fn center(v: &NSTextField) {
    v.setAlignment(NSTextAlignment::Center)
}
pub fn icon(name: &str, size: f64) -> Option<R<NSImage>> {
    let img = NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(name), None)?;
    let cfg = NSImageSymbolConfiguration::configurationWithPointSize_weight(size, 0.);
    img.imageWithSymbolConfiguration(&cfg).or(Some(img))
}
pub fn symbol(parent: &NSView, bounds: NSRect, name: &str, size: f64, color: Color) {
    let v = NSImageView::initWithFrame(NSImageView::alloc(mtm()), bounds);
    v.setImage(icon(name, size).as_deref());
    v.setContentTintColor(Some(&rgb(color)));
    parent.addSubview(&v);
}
pub fn attributed(
    text: &str,
    size: f64,
    weight: f64,
    color: Color,
) -> R<NSMutableAttributedString> {
    let s =
        NSMutableAttributedString::initWithString(NSMutableAttributedString::alloc(), &ns(text));
    let range = NSRange::new(0, s.length());
    // SAFETY: Font and foreground color take the indicated AppKit classes. Range spans UTF-16 text.
    unsafe {
        s.addAttribute_value_range(NSFontAttributeName, &font(size, weight), range);
        s.addAttribute_value_range(NSForegroundColorAttributeName, &rgb(color), range);
    }
    s
}
pub fn rich(parent: &NSView, x: f64, y: f64, width: f64, content: &NSAttributedString) -> f64 {
    let v = NSTextField::wrappingLabelWithString(ns_string!(""), mtm());
    v.setSelectable(true);
    v.setEditable(false);
    v.setMaximumNumberOfLines(0);
    v.setPreferredMaxLayoutWidth(width);
    v.setAttributedStringValue(content);
    v.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
    v.setFrame(rect(x, y, width, 24.));
    let h = v
        .sizeThatFits(NSSize::new(width, 1_000_000.))
        .height
        .ceil()
        .max(18.)
        + 2.;
    v.setFrame(rect(x, y, width, h));
    parent.addSubview(&v);
    h
}
pub fn wrap(parent: &NSView, bounds: NSRect, text: &str, size: f64, color: Color) -> f64 {
    rich(
        parent,
        bounds.origin.x,
        bounds.origin.y,
        bounds.size.width,
        &attributed(text, size, REG, color),
    )
}

define_class!(
    // SAFETY: NSButton retains this owned command for exactly its own lifetime.
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    #[ivars=Action]
    pub struct CommandButton;
    impl CommandButton {
        #[unsafe(method(invokeControl:))]
        fn invoke(&self,_sender:&NSButton) {enqueue(self.ivars().clone());}
    }
);
pub fn button(
    parent: &NSView,
    bounds: NSRect,
    action: Action,
    text: &str,
    image: &str,
    size: f64,
    color: Color,
) -> R<CommandButton> {
    let obj = CommandButton::alloc(mtm()).set_ivars(action);
    // SAFETY: The target is this same live button. The selector takes the NSButton sender.
    let b: R<CommandButton> = unsafe { msg_send![super(obj),initWithFrame:bounds] };
    unsafe {
        b.setTarget(Some(&b));
        b.setAction(Some(sel!(invokeControl:)))
    }
    b.setBordered(false);
    b.setImageHugsTitle(true);
    b.setFont(Some(&font(size, MED)));
    b.setContentTintColor(Some(&rgb(color)));
    let title = if !text.is_empty() && !image.is_empty() {
        format!("  {text}")
    } else {
        text.to_owned()
    };
    b.setAttributedTitle(&attributed(&title, size, MED, color));
    b.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    if !image.is_empty() {
        b.setImage(icon(image, if text.is_empty() { size } else { size + 0.5 }).as_deref());
        b.setImagePosition(if text.is_empty() {
            NSCellImagePosition::ImageOnly
        } else {
            NSCellImagePosition::ImageLeft
        });
    }
    parent.addSubview(&b);
    b
}
pub fn outline(
    parent: &NSView,
    bounds: NSRect,
    action: Action,
    text: &str,
    image: &str,
) -> R<CommandButton> {
    let b = button(parent, bounds, action, text, image, 14., INK);
    style(&b, WHITE, 10., Some(BORDER));
    b
}
pub fn hint(v: &NSView, t: &str) {
    v.setToolTip(Some(&ns(t)));
    if let Some(b) = v.downcast_ref::<CommandButton>()
        && b.title().length() == 0
    {
        b.setAccessibilityLabel(Some(&ns(t)))
    }
}
pub fn scroll(parent: &NSView, bounds: NSRect) -> (R<NSScrollView>, R<Surface>) {
    let s = NSScrollView::initWithFrame(NSScrollView::alloc(mtm()), bounds);
    s.setDrawsBackground(false);
    s.setHasVerticalScroller(true);
    s.setAutohidesScrollers(true);
    let d = Surface::make(rect(0., 0., bounds.size.width, bounds.size.height));
    s.setDocumentView(Some(&d));
    parent.addSubview(&s);
    (s, d)
}
pub fn scroll_y(s: &NSScrollView, y: f64) {
    let clip = s.contentView();
    clip.scrollToPoint(NSPoint::new(0., y.max(0.)));
    s.reflectScrolledClipView(&clip);
}
pub fn field(parent: &NSView, bounds: NSRect, value: &str, placeholder: &str) -> R<NSTextField> {
    let f = NSTextField::initWithFrame(NSTextField::alloc(mtm()), bounds);
    f.setStringValue(&ns(value));
    f.setPlaceholderString(Some(&ns(placeholder)));
    f.setFont(Some(&font(14., REG)));
    parent.addSubview(&f);
    f
}
pub fn select(
    parent: &NSView,
    bounds: NSRect,
    titles: &[String],
    selected: usize,
) -> R<NSPopUpButton> {
    let p = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm()), bounds, false);
    p.setFont(Some(&font(13., REG)));
    for title in titles {
        p.addItemWithTitle(&ns(title));
    }
    if !titles.is_empty() {
        p.selectItemAtIndex(selected.min(titles.len() - 1) as isize)
    }
    parent.addSubview(&p);
    p
}
define_class!(
    // SAFETY: Only intercept Return in this composer's native keyDown: callback.
    #[unsafe(super(NSTextView))]
    #[thread_kind=MainThreadOnly]
    pub struct Composer;
    impl Composer {
        #[unsafe(method(keyDown:))]
        fn key_down(&self,event:&NSEvent){
            if matches!(event.keyCode(),36|76)&& !event.modifierFlags().contains(NSEventModifierFlags::Shift)
                && !self.hasMarkedText(){
                if !event.isARepeat(){enqueue(Action::Submit)}
            }else{
                // SAFETY: Forward the original event for normal text input, including IME composition.
                unsafe {let _:()=msg_send![super(self),keyDown:event];}
            }
        }
    }
);
impl Composer {
    pub fn make(parent: &NSView) -> (R<NSScrollView>, R<Self>) {
        let bounds = rect(0., 0., 420., 44.);
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm()), bounds);
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        let obj = Self::alloc(mtm()).set_ivars(());
        // SAFETY: NSTextView's frame initializer creates its text system.
        let input: R<Composer> = unsafe { msg_send![super(obj),initWithFrame:bounds] };
        input.setRichText(false);
        input.setAllowsUndo(true);
        input.setDrawsBackground(false);
        input.setAccessibilityLabel(Some(ns_string!("Message")));
        input.setFont(Some(&font(16., REG)));
        input.setTextColor(Some(&rgb(INK)));
        input.setMinSize(NSSize::new(0., 36.));
        input.setMaxSize(NSSize::new(1_000_000., 1_000_000.));
        input.setHorizontallyResizable(false);
        input.setVerticallyResizable(true);
        input.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        input.setAutomaticDashSubstitutionEnabled(false);
        input.setAutomaticQuoteSubstitutionEnabled(false);
        input.setAutomaticTextReplacementEnabled(false);
        input.setAutomaticSpellingCorrectionEnabled(false);
        // SAFETY: This main-thread NSTextView owns its text system.
        if let Some(container) = unsafe { input.textContainer() } {
            container.setWidthTracksTextView(true)
        }
        scroll.setDocumentView(Some(&input));
        parent.addSubview(&scroll);
        (scroll, input)
    }
}

define_class!(
    // SAFETY: One owned command per native menu item, invoked on the main thread.
    #[unsafe(super(NSMenuItem))]
    #[thread_kind=MainThreadOnly]
    #[ivars=Action]
    struct CommandItem;
    impl CommandItem{
        #[unsafe(method(performMenu:))]
        fn invoke(&self,_:&NSMenuItem){enqueue(self.ivars().clone());}
    }
);
pub fn menu_action(menu: &NSMenu, action: Action, title: &str, key: &str) {
    let obj = CommandItem::alloc(mtm()).set_ivars(action);
    // SAFETY: Designated NSMenuItem initializer. The selector belongs to this same item.
    let item: R<CommandItem> = unsafe {
        msg_send![super(obj),initWithTitle:&*ns(title),action:sel!(performMenu:),keyEquivalent:&*ns(key)]
    };
    unsafe { item.setTarget(Some(&item)) }
    menu.addItem(&item)
}
pub fn copy(text: &str) {
    let pb = NSPasteboard::generalPasteboard();
    pb.clearContents();
    // SAFETY: System pasteboard type for Unicode strings.
    pb.setString_forType(&ns(text), unsafe { NSPasteboardTypeString });
}
pub fn prompt(title: &str, message: &str, accept: &str) -> bool {
    let a = NSAlert::new(mtm());
    a.setMessageText(&ns(title));
    a.setInformativeText(&ns(message));
    a.addButtonWithTitle(ns_string!("Cancel"));
    a.addButtonWithTitle(&ns(accept));
    a.runModal() == 1001
}
pub fn open_link(link: &str) {
    if let Some(url) = NSURL::URLWithString(&ns(link)) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}
pub fn base_window(frame: NSRect, sheet: bool) -> R<NSWindow> {
    let mask = if sheet {
        NSWindowStyleMask::Titled
    } else {
        NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable
            | NSWindowStyleMask::FullSizeContentView
    };
    // SAFETY: AppKit main thread. Retained windows must not autorelease when closed.
    let w = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm()),
            frame,
            mask,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { w.setReleasedWhenClosed(false) }
    w.setTitle(ns_string!("Harness²"));
    w.setBackgroundColor(Some(&rgb(WHITE)));
    if !sheet {
        w.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        w.setTitlebarAppearsTransparent(true);
        w.setMovableByWindowBackground(true);
        w.setContentMinSize(NSSize::new(790., 570.));
        w.center();
    }
    w
}
