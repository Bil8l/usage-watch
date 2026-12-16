// Test-only entry point. No account discovery, updater, polling, or configuration writes.
use std::{
    cell::{OnceCell, RefCell},
    rc::Rc,
};
use usage_watch::{core::config::default_config, json::Json, json_obj, platform::window::*};

fn main() {
    let slot: Rc<OnceCell<Rc<RefCell<AppWindow>>>> = Rc::new(OnceCell::new());
    let handle = slot.clone();
    let callbacks = WindowCallbacks {
        on_webview_event: Box::new(move |event| {
            let win = handle.get().unwrap().borrow();
            match event {
                WebViewEvent::Ready => win.show_and_focus(),
                WebViewEvent::Invoke { id, channel, args } => {
                    let result = match channel.as_str() {
                        #[cfg(target_os = "macos")]
                        "test:capture" => {
                            extern "C" {
                                fn uw_test_snapshot(name: *const std::ffi::c_char);
                            }
                            let name = match args.as_str() {
                                Some("accounts") => "accounts.png",
                                Some("preferences") => "preferences.png",
                                Some("about") => "about.png",
                                  Some("agents") => "agents.png",
                                Some("widget") => "widget.png",
                                _ => std::process::exit(1),
                            };
                            let path = std::ffi::CString::new(name).unwrap();
                            unsafe { uw_test_snapshot(path.as_ptr()) };
                            return;
                        }
                        "app:get-state" => json_obj! {
                            "supportUrl" => usage_watch::assets::support_url().map(Json::Str).unwrap_or(Json::Null),
                            "analytics" => json_obj! { "region" => "EU", "enabled" => true },
                            "config" => default_config(),
                            "architecture" => std::env::consts::ARCH,
                            "updater" => json_obj! {
                                "currentVersion" => env!("CARGO_PKG_VERSION"),
                                "runtimeMode" => "portable",
                                "error" => "PRIVATE_TEST_DATA"
                            },
                            "snapshot" => json_obj! { "providers" => Json::array() }
                        },
                        "analytics:consent" => Json::Bool(true),
                        "account:rescan" => json_obj! {
                            "scannedAt" => 1_797_163_200_000i64,
                            "accounts" => vec![json_obj! {
                                "providerType" => "codex",
                                "accountKey" => "acct-demo",
                                "email" => "demo@example.com",
                                "label" => "demo",
                                "alias" => "",
                                "sourceLabel" => "Codex CLI",
                                "reason" => "removed",
                                "providerRemoved" => false,
                                "providerDisabled" => false,
                            }],
                        },
                        "account:add" | "account:restore" => {
                            let update = Json::parse(r#"{
                                "type":"event","channel":"quota:update","data":{"providers":[{
                                    "id":"codex","providerType":"codex","accountKey":"acct-demo",
                                    "accountEmail":"demo@example.com","accountLabel":"demo",
                                    "name":"ChatGPT / Codex","status":"live",
                                    "sections":[{"id":"usage","buckets":[
                                        {"label":"5 hours","remainingPct":63,"usedPct":37},
                                        {"label":"Weekly","remainingPct":82,"usedPct":18}
                                    ]}]
                                }],"accounts":[{"providerType":"codex","accountKey":"acct-demo","email":"demo@example.com","alias":"","sourceLabel":"Codex CLI"}]}
                            }"#).unwrap();
                            win.post_web_json(&update);
                            json_obj! { "ok" => true }
                        }
                        "quota:refresh" => {
                            let update = Json::parse(r#"{
                                "type":"event","channel":"quota:update","data":{"providers":[{
                                    "id":"codex","name":"ChatGPT / Codex","status":"live",
                                    "sections":[{"id":"usage","buckets":[
                                        {"label":"5 hours","remainingPct":63,"usedPct":37},
                                        {"label":"Weekly","remainingPct":82,"usedPct":18}
                                    ]}]
                                }]}
                            }"#).unwrap();
                            win.post_web_json(&update);
                            Json::Null
                        }
                        "window:fit-height" => {
                            let height = args.get_f64("height").unwrap().ceil() as i32;
                            win.fit_to_height(
                                height,
                                args.get_bool("auto").unwrap_or(false),
                                args.get_bool("instant").unwrap_or(false),
                                true,
                            );
                            Json::Null
                        }
                        "test:result" => {
                            println!("UI smoke: {:?}", args);
                            std::process::exit(if args.get_bool("passed") == Some(true) {
                                0
                            } else {
                                1
                            });
                        }
                        _ => Json::Null,
                    };
                    win.post_web_json(&json_obj! {
                        "type" => "response", "id" => id as f64, "ok" => true, "result" => result
                    });
                }
                WebViewEvent::ProcessFailed(_) => std::process::exit(1),
                _ => {}
            }
        }),
        on_query_tray_state: Box::new(|| TrayMenuState {
            window_visible: true,
            pinned: false,
            updater_status: "idle".into(),
            latest_version: None,
            can_auto_update: false,
            release_url: String::new(),
        }),
        on_before_quit: Box::new(|| std::process::exit(1)),
        on_visibility_changed: Box::new(|_| {}),
        on_tray_command: Box::new(|_| {}),
        on_balloon_click: Box::new(|| {}),
        on_bounds_changed: Box::new(|_| {}),
    };
    let bounds = DipRect {
        x: 48,
        y: 48,
        width: 344,
        height: 182,
    };
    let win = AppWindow::create(bounds, false, 1.0, false, false, callbacks).unwrap();
    assert!(slot.set(win.clone()).is_ok());
    win.borrow().run_message_loop();
    std::process::exit(1);
}
