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
                                    "supportsPing":true,"hasPersistentSession":true,
                                    "sections":[{"id":"usage","buckets":[
                                        {"id":"codex-primary","label":"5 hours","remainingPct":63,"usedPct":37},
                                        {"label":"Weekly","remainingPct":82,"usedPct":18}
                                    ]}]
                                }],"accounts":[{"providerType":"codex","accountKey":"acct-demo","email":"demo@example.com","alias":"","sourceLabel":"Codex CLI","supportsPing":true,"hasPersistentSession":true}]}
                            }"#).unwrap();
                            win.post_web_json(&update);
                            json_obj! { "ok" => true }
                        }
                        "account:ping" => {
                            let provider_type = args.get_str("providerType").unwrap_or("codex");
                            let account_key = args.get_str("accountKey").unwrap_or("acct-demo");
                            if provider_type == "antigravity" && account_key == "a2" {
                                json_obj! {
                                    "ok" => false,
                                    "providerType" => provider_type,
                                    "accountKey" => account_key,
                                    "requestSent" => false,
                                    "requestSucceeded" => false,
                                    "timerVerified" => false,
                                    "verificationState" => "failed",
                                    "needsAuth" => true,
                                    "error" => "Sign in to this account in Usage Watch first.",
                                    "message" => "Sign in to this account in Usage Watch first.",
                                }
                            } else {
                                let reset_at_ms = usage_watch::time::now_ms() + 17_940_000;
                                let reset_at = usage_watch::time::format_iso_utc(reset_at_ms);
                                json_obj! {
                                    "ok" => true,
                                    "providerType" => provider_type,
                                    "accountKey" => account_key,
                                    "requestSent" => true,
                                    "requestSucceeded" => true,
                                    "timerVerified" => true,
                                    "verificationState" => "started",
                                    "message" => "Request sent Â· 5h timer started (4h 59m)",
                                    "after" => json_obj! {
                                        "bucketId" => "codex-primary",
                                        "resetAt" => reset_at,
                                        "resetAtMs" => reset_at_ms,
                                        "remainingPct" => 99.0,
                                        "timerActive" => true,
                                    },
                                }
                            }
                        }
                        "account:sign-in" => {
                            let provider_type = args.get_str("providerType").unwrap_or("codex");
                            win.post_web_json(&json_obj! {
                                "type" => "event",
                                "channel" => "account:auth-state",
                                "data" => json_obj! {
                                    "providerType" => provider_type,
                                    "status" => "done",
                                    "message" => "Signed in demo",
                                    "accountKey" => "acct-demo",
                                    "email" => "demo@example.com",
                                }
                            });
                            json_obj! {
                                "ok" => true,
                                "providerType" => provider_type,
                                "accountKey" => "acct-demo",
                                "email" => "demo@example.com",
                                "label" => "demo",
                            }
                        }
                        "account:sign-in-cancel" => json_obj! { "ok" => true },
                        "quota:refresh" => {
                            let update = Json::parse(r#"{
                                "type":"event","channel":"quota:update","data":{"providers":[{
                                    "id":"codex","name":"ChatGPT / Codex","status":"live",
                                    "supportsPing":true,"hasPersistentSession":true,
                                    "sections":[{"id":"usage","buckets":[
                                        {"id":"codex-primary","label":"5 hours","remainingPct":63,"usedPct":37},
                                        {"label":"Weekly","remainingPct":82,"usedPct":18}
                                    ]}]
                                }]}
                            }"#).unwrap();
                            win.post_web_json(&update);
                            Json::Null
                        }
                        "window:fit-height" => {
                            let height = args.get_f64("height").unwrap().ceil() as i32;
                            #[cfg(windows)]
                            if let Some(width) = args.get_i64("width") {
                                win.fit_view_width(width as i32);
                            }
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
