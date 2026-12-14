//! Menu bar UI: an icon in the menu bar whose menu shows the connection and the streamed
//! displays, and holds the settings. The menu is rebuilt every time it opens.

use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{
    AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSControlStateValueOff, NSControlStateValueOn,
    NSImage, NSMenu, NSMenuDelegate, NSMenuItem, NSStatusBar, NSStatusItem,
    NSVariableStatusItemLength, NSWorkspace,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSSize, NSString, NSURL};
use objc2_service_management::{SMAppService, SMAppServiceStatus};
use tracing::warn;

use crate::input;
use crate::settings::{App, Connection, Resolution, log_path};

use crate::settings::QUALITY;

pub struct Ivars {
    app: Arc<App>,
    /// The menu bar icon, dimmed while turned off.
    item: std::cell::OnceCell<Retained<NSStatusItem>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FMDMenuController"]
    #[ivars = Ivars]
    pub struct MenuController;

    unsafe impl NSObjectProtocol for MenuController {}

    unsafe impl NSMenuDelegate for MenuController {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            self.rebuild(menu);
        }
    }

    impl MenuController {
        #[unsafe(method(selectSession:))]
        fn select_session(&self, sender: &NSMenuItem) {
            let t = sender.tag();
            let app = &self.ivars().app;
            *app.pick.lock().unwrap() = Some((t >= 0).then_some(t as u32));
            app.picked.notify_one();
        }

        #[unsafe(method(togglePower:))]
        fn toggle_power(&self, _sender: &NSMenuItem) {
            let on = !self.ivars().app.settings().enabled;
            self.ivars().app.set_enabled(on);
            self.show_power(on);
        }

        #[unsafe(method(toggleMouseEscape:))]
        fn toggle_mouse_escape(&self, _sender: &NSMenuItem) {
            let on = !self.ivars().app.settings().mouse_escape;
            self.ivars().app.update_settings_quietly(|s| s.mouse_escape = on);
            crate::escape::set_enabled(on);
        }

        #[unsafe(method(toggleMirror:))]
        fn toggle_mirror(&self, _sender: &NSMenuItem) {
            self.ivars().app.update_settings(|s| s.mirror_main = !s.mirror_main);
        }

        #[unsafe(method(setVirtualCount:))]
        fn set_virtual_count(&self, sender: &NSMenuItem) {
            let n = sender.tag() as u32;
            self.ivars().app.update_settings(|s| s.set_count(n as usize));
        }

        #[unsafe(method(setResolution:))]
        fn set_resolution(&self, sender: &NSMenuItem) {
            if let Some(r) = Resolution::PRESETS.get(sender.tag() as usize) {
                let r = *r;
                self.ivars().app.update_settings(|s| s.resolution = r);
            }
        }

        #[unsafe(method(setQuality:))]
        fn set_quality(&self, sender: &NSMenuItem) {
            if let Some((_, mbps)) = QUALITY.get(sender.tag() as usize) {
                let mbps = *mbps;
                self.ivars().app.update_settings(|s| s.bitrate_mbps = mbps);
            }
        }

        #[unsafe(method(askAccessibility:))]
        fn ask_accessibility(&self, _sender: &NSMenuItem) {
            input::accessibility_trusted(true);
        }

        #[unsafe(method(toggleLogin:))]
        fn toggle_login(&self, _sender: &NSMenuItem) {
            unsafe {
                let svc = SMAppService::mainAppService();
                let r = if svc.status() == SMAppServiceStatus::Enabled { svc.unregisterAndReturnError() } else { svc.registerAndReturnError() };
                if let Err(e) = r {
                    warn!("Open at Login: {}", e.localizedDescription());
                }
            }
        }

        #[unsafe(method(showLog:))]
        fn show_log(&self, _sender: &NSMenuItem) {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&log_path().to_string_lossy()));
            NSWorkspace::sharedWorkspace().openURL(&url);
        }

        #[unsafe(method(noop:))]
        fn noop(&self, _sender: &NSMenuItem) {}

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: &NSMenuItem) {
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        }
    }
);

impl MenuController {
    fn new(app: Arc<App>, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            app,
            item: Default::default(),
        });
        unsafe { msg_send![super(this), init] }
    }

    /// Dim the menu bar icon while turned off.
    fn show_power(&self, on: bool) {
        if let Some(b) = self.ivars().item.get().and_then(|i| i.button(self.mtm())) {
            b.setAppearsDisabled(!on);
            b.setToolTip(Some(&NSString::from_str(if on {
                "Frame Display"
            } else {
                "Frame Display (off)"
            })));
        }
    }

    fn item(
        &self,
        title: &str,
        action: Option<Sel>,
        tag: isize,
        checked: bool,
    ) -> Retained<NSMenuItem> {
        let mtm = self.mtm();
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                action,
                &NSString::new(),
            )
        };
        if action.is_some() {
            unsafe { item.setTarget(Some(self as &AnyObject)) };
        } else {
            item.setEnabled(false);
        }
        item.setTag(tag);
        item.setState(if checked {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        item
    }

    fn info(&self, menu: &NSMenu, title: &str) {
        menu.addItem(&self.item(title, None, 0, false));
    }

    fn submenu(&self, menu: &NSMenu, title: &str, items: Vec<Retained<NSMenuItem>>) {
        let mtm = self.mtm();
        let sub = NSMenu::new(mtm);
        for i in &items {
            sub.addItem(i);
        }
        let parent = self.item(title, Some(sel!(noop:)), 0, false);
        parent.setEnabled(true);
        parent.setSubmenu(Some(&sub));
        menu.addItem(&parent);
    }

    fn rebuild(&self, menu: &NSMenu) {
        let mtm = self.mtm();
        let app = &self.ivars().app;
        let s = app.settings();
        let st = app.status.lock().unwrap().clone();
        menu.removeAllItems();

        self.info(menu, "Frame Display");
        menu.addItem(&self.item(
            if s.enabled { "Turn Off" } else { "Turn On" },
            Some(sel!(togglePower:)),
            0,
            false,
        ));
        match &st.connection {
            _ if !s.enabled => self.info(menu, "Off: your headset can't connect"),
            Connection::Waiting => self.info(menu, "Waiting for your Steam Frame…"),
            Connection::Connected { device, address } => {
                self.info(menu, &format!("Connected to {device} ({address})"));
                self.info(
                    menu,
                    &format!(
                        "{} displays · {:.0} fps · {:.1} Mbit/s",
                        st.displays.len(),
                        st.fps,
                        st.mbps
                    ),
                );
                for d in &st.displays {
                    self.info(menu, &format!("    {d}"));
                }
                if st.headset_only {
                    self.info(menu, "Headset only: the Mac's screens are off");
                }
                if !st.sessions.is_empty() {
                    let mut items: Vec<_> = st
                        .sessions
                        .iter()
                        .enumerate()
                        .map(|(i, n)| {
                            self.item(
                                n,
                                Some(sel!(selectSession:)),
                                i as isize,
                                st.active_session == Some(i as u32),
                            )
                        })
                        .collect();
                    items.push(self.item("New Session", Some(sel!(selectSession:)), -1, false));
                    let active = st
                        .active_session
                        .and_then(|i| st.sessions.get(i as usize))
                        .map_or("none".to_string(), |n| n.clone());
                    self.submenu(menu, &format!("Session: {active}"), items);
                }
            }
        }
        if let Some(e) = &st.error {
            self.info(
                menu,
                &format!("⚠︎ {}", e.chars().take(80).collect::<String>()),
            );
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm));

        menu.addItem(&self.item(
            "Show Mac Display in Headset (Mac screens off)",
            Some(sel!(toggleMirror:)),
            0,
            s.mirror_main,
        ));
        menu.addItem(&self.item(
            "Mouse Into VR (past a screen's outer edge)",
            Some(sel!(toggleMouseEscape:)),
            0,
            s.mouse_escape,
        ));
        let counts = (0..=crate::settings::MAX_VIRTUAL as isize)
            .map(|n| {
                let t = match n {
                    0 => "None".to_string(),
                    1 => "1 display".to_string(),
                    n => format!("{n} displays"),
                };
                self.item(
                    &t,
                    Some(sel!(setVirtualCount:)),
                    n,
                    s.slots().len() == n as usize,
                )
            })
            .collect();
        self.submenu(
            menu,
            &format!("Virtual Displays: {}", s.slots().len()),
            counts,
        );
        let res = Resolution::PRESETS
            .iter()
            .enumerate()
            .map(|(i, r)| {
                self.item(
                    &r.label(),
                    Some(sel!(setResolution:)),
                    i as isize,
                    *r == s.resolution,
                )
            })
            .collect();
        self.submenu(menu, &format!("Resolution: {}", s.resolution.label()), res);
        let q = QUALITY
            .iter()
            .enumerate()
            .map(|(i, (t, m))| {
                self.item(t, Some(sel!(setQuality:)), i as isize, *m == s.bitrate_mbps)
            })
            .collect();
        self.submenu(menu, "Quality", q);
        menu.addItem(&NSMenuItem::separatorItem(mtm));

        if !input::accessibility_trusted(false) {
            menu.addItem(&self.item(
                "Allow Clicks from the Headset…",
                Some(sel!(askAccessibility:)),
                0,
                false,
            ));
        }
        let login =
            unsafe { SMAppService::mainAppService().status() } == SMAppServiceStatus::Enabled;
        menu.addItem(&self.item("Open at Login", Some(sel!(toggleLogin:)), 0, login));
        menu.addItem(&self.item("Show Log", Some(sel!(showLog:)), 0, false));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        let quit = self.item("Quit Frame Display", Some(sel!(quit:)), 0, false);
        quit.setKeyEquivalent(&NSString::from_str("q"));
        menu.addItem(&quit);
    }
}

fn status_icon() -> Option<Retained<NSImage>> {
    // Bundled template image (Contents/Resources/StatusIcon.png, drawn at 2×).
    let exe = std::env::current_exe().ok()?;
    let path = exe.parent()?.parent()?.join("Resources/StatusIcon.png");
    let img =
        NSImage::initWithContentsOfFile(NSImage::alloc(), &NSString::from_str(path.to_str()?))?;
    img.setSize(NSSize {
        width: 18.0,
        height: 18.0,
    });
    img.setTemplate(true);
    Some(img)
}

thread_local! {
    /// The menu bar item (main thread only), for the headset-only mark.
    static STATUS_ITEM: std::cell::OnceCell<Retained<NSStatusItem>> = const { std::cell::OnceCell::new() };
}

/// Show or clear the "Headset only" mark next to the menu bar icon (from any thread). It is
/// visible in the headset, since the Mac's display is shown there.
pub fn indicate_headset_only(on: bool) {
    dispatch2::DispatchQueue::main().exec_async(move || {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        STATUS_ITEM.with(|c| {
            if let Some(button) = c.get().and_then(|i| i.button(mtm)) {
                button.setTitle(&NSString::from_str(if on { " Headset only" } else { "" }));
            }
        });
    });
}

/// Run the menu bar app on the main thread (never returns).
pub fn run(app: Arc<App>, show_menu: bool) {
    let mtm = MainThreadMarker::new().expect("UI must run on the main thread");
    let nsapp = NSApplication::sharedApplication(mtm);
    nsapp.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let _keep: Option<(
        Retained<NSStatusItem>,
        Retained<MenuController>,
        Retained<NSMenu>,
    )> = show_menu.then(|| {
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = item.button(mtm) {
            match status_icon() {
                Some(img) => button.setImage(Some(&img)),
                None => button.setTitle(&NSString::from_str("◫")),
            }
            button.setToolTip(Some(&NSString::from_str("Frame Display")));
        }
        let on = app.settings().enabled;
        let controller = MenuController::new(app, mtm);
        let _ = controller.ivars().item.set(item.clone());
        STATUS_ITEM.with(|c| {
            let _ = c.set(item.clone());
        });
        controller.show_power(on);
        let menu = NSMenu::new(mtm);
        menu.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
        controller.rebuild(&menu);
        item.setMenu(Some(&menu));
        (item, controller, menu)
    });
    nsapp.run();
}
