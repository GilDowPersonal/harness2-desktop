mod desktop;
mod dialogs;
mod graph;
mod history;
mod import;
mod transcript;
mod view;

use desktop::Desktop;
use objc2::{
    DefinedClass, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::ProtocolObject,
    sel,
};
use objc2_app_kit::*;
use objc2_foundation::{MainThreadMarker, NSNotification, NSObject, NSObjectProtocol, NSTimer};
use std::cell::{OnceCell, RefCell};
use view::*;

#[derive(Debug, Clone)]
pub enum Action {
    Import,
    New,
    Open(usize),
    Search,
    Sidebar,
    Graph,
    Expand,
    Settings,
    ApplySettings,
    Manage(usize),
    Rename(usize),
    Delete(usize),
    Submit,
    Send,
    Mode(usize),
    Example(usize),
    Copy(usize),
    Follow(usize, usize),
    Retry(usize),
    SelectRun(usize),
    Providers,
    SetProvider(usize),
    SetModel(String),
    ModelMenu,
    Connect(usize),
    Configure(usize),
    Remove(usize),
    CancelAuth,
    AccountMenu,
    Account(String),
    AddAccount,
    Refresh,
    Discover,
    GoogleClient,
    Usage,
    Link(&'static str),
    Close,
    Steps(bool),
    Node(String),
    Inspect(String),
    Compare(String),
    Round(usize),
    CopyStage(String),
    Quit,
    Bottom,
}
thread_local! {static QUEUE:RefCell<Vec<Action>>=const {RefCell::new(Vec::new())};}
fn enqueue(action: Action) {
    QUEUE.with(|q| q.borrow_mut().push(action))
}

#[derive(Default)]
struct Lifetime {
    app: OnceCell<RefCell<Desktop>>,
}
define_class!(
    // SAFETY: The Cocoa delegate is kept alive for the whole main run loop.
    #[unsafe(super(NSObject))]
    #[thread_kind=MainThreadOnly]
    #[ivars=Lifetime]
    struct Delegate;
    unsafe impl NSObjectProtocol for Delegate {}
    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn ready(&self,_:&NSNotification){
            let Some(d)=Desktop::new() else{
                NSApplication::sharedApplication(mtm()).terminate(None);return
            };
            d.window.setDelegate(Some(ProtocolObject::from_ref(self)));
            d.window.makeKeyAndOrderFront(None);
            d.window.makeFirstResponder(Some(&d.input));
            self.ivars().app.set(RefCell::new(d)).ok();
            let app=NSApplication::sharedApplication(mtm());
            app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
            #[allow(deprecated)]app.activateIgnoringOtherApps(true);
            // SAFETY: The registered selector takes the timer. Cocoa retains the delegate.
            unsafe {NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                0.055,self,sel!(tick:),None,true);}
        }
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self,_:&NSApplication)->NSApplicationTerminateReply{
            let Some(cell)=self.ivars().app.get() else{return NSApplicationTerminateReply::TerminateNow};
            if cell.try_borrow().is_ok_and(|ui|ui.exiting&&ui.drained()){
                return NSApplicationTerminateReply::TerminateNow
            }
            enqueue(Action::Quit);
            NSApplicationTerminateReply::TerminateCancel
        }
        #[unsafe(method(applicationWillTerminate:))]
        fn terminated(&self,_:&NSNotification){
            if let Some(d)=self.ivars().app.get() && let Ok(mut ui)=d.try_borrow_mut(){ui.stop_and_save()}
        }
    }
    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowDidResize:))]
        fn resized(&self,_:&NSNotification){
            if let Some(d)=self.ivars().app.get() && let Ok(mut ui)=d.try_borrow_mut(){ui.resize()}
        }
        #[unsafe(method(windowShouldClose:))]
        fn close(&self,_:&NSWindow)->bool{enqueue(Action::Quit);false}
    }
    impl Delegate{
        #[unsafe(method(tick:))]
        fn tick(&self,_:&NSTimer){
            let Some(cell)=self.ivars().app.get() else{return};
            let Ok(mut ui)=cell.try_borrow_mut() else{return};
            let actions=QUEUE.with(|q|q.take());
            for action in actions {if ui.exiting{break} ui.act(action)}
            ui.poll();
            if ui.exiting && ui.drained(){
                drop(ui);
                NSApplication::sharedApplication(mtm()).terminate(None);
            }
        }
    }
);
fn menu_bar(app: &NSApplication) {
    let bar = NSMenu::new(mtm());
    let section = |title: &str| {
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm()), &ns(title));
        let item = NSMenuItem::new(mtm());
        item.setSubmenu(Some(&menu));
        bar.addItem(&item);
        menu
    };
    let normal = |menu: &NSMenu, title: &str, key: &str, selector| {
        // SAFETY: Standard one-argument actions are routed to the first responder.
        unsafe {
            menu.addItemWithTitle_action_keyEquivalent(&ns(title), Some(selector), &ns(key));
        }
    };
    let main = section("Harness²");
    normal(
        &main,
        "About Harness²",
        "",
        sel!(orderFrontStandardAboutPanel:),
    );
    menu_action(&main, Action::Settings, "Settings…", ",");
    main.addItem(&NSMenuItem::separatorItem(mtm()));
    normal(&main, "Hide Harness²", "h", sel!(hide:));
    menu_action(&main, Action::Quit, "Quit Harness²", "q");
    let file = section("File");
    menu_action(&file, Action::New, "New Chat", "n");
    menu_action(&file, Action::Search, "Search Chats", "f");
    menu_action(&file, Action::Import, "Import Harness² Runs…", "");
    normal(&file, "Close Window", "w", sel!(performClose:));
    let edit = section("Edit");
    for (name, key, sel) in [
        ("Undo", "z", sel!(undo:)),
        ("Redo", "Z", sel!(redo:)),
        ("Cut", "x", sel!(cut:)),
        ("Copy", "c", sel!(copy:)),
        ("Paste", "v", sel!(paste:)),
        ("Select All", "a", sel!(selectAll:)),
    ] {
        normal(&edit, name, key, sel)
    }
    let view = section("View");
    menu_action(&view, Action::Sidebar, "Toggle Sidebar", "b");
    menu_action(&view, Action::Graph, "Toggle Run Graph", "g");
    menu_action(&view, Action::Bottom, "Scroll to Latest", "j");
    let window = section("Window");
    normal(&window, "Minimize", "m", sel!(performMiniaturize:));
    normal(&window, "Zoom", "", sel!(performZoom:));
    app.setMainMenu(Some(&bar));
    app.setWindowsMenu(Some(&window));
}
fn main() {
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    let obj = Delegate::alloc(mtm).set_ivars(Lifetime::default());
    // SAFETY: NSObject initializer and AppKit's global appearance constant.
    let delegate: Retained<Delegate> = unsafe { msg_send![super(obj), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    if let Some(mode) = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua }) {
        app.setAppearance(Some(&mode));
    }
    menu_bar(&app);
    app.run();
}
