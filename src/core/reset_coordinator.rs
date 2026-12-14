//! Reset Credit Coordinator (modeled on pingdotgg/t3code's ResetCreditCoordinator).
//!
//! - Serializes reset credit redemptions per account so double-clicks cannot double-spend.
//! - Reuses the same idempotency key across transient network/timeout retries until a
//!   settled outcome is confirmed, preventing duplicate redemptions.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::json::Json;
use crate::json_obj;
use crate::platform::crypto::random_uuid_v4;

#[derive(Debug, Default)]
struct AccountState {
    busy: bool,
    pending_key: Option<String>,
}

struct BusyGuard<'a> {
    accounts: &'a Mutex<HashMap<String, AccountState>>,
    account_key: String,
    active: bool,
}

impl<'a> BusyGuard<'a> {
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let mut guard = self.accounts.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(st) = guard.get_mut(&self.account_key) {
                st.busy = false;
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct ResetCreditCoordinator {
    accounts: Mutex<HashMap<String, AccountState>>,
}

impl ResetCreditCoordinator {
    pub fn new() -> Self {
        Self {
            accounts: Mutex::new(HashMap::new()),
        }
    }

    pub fn redeem<F, S>(&self, account_key: &str, consume_fn: F, is_settled_error: S) -> Json
    where
        F: FnOnce(&str) -> Json,
        S: FnOnce(&Json) -> bool,
    {
        let idempotency_key = {
            let mut guard = self.accounts.lock().unwrap_or_else(|e| e.into_inner());
            let st = guard.entry(account_key.to_string()).or_default();
            if st.busy {
                return json_obj! {
                    "ok" => false,
                    "error" => "A reset claim is already in progress.",
                };
            }
            st.busy = true;
            if let Some(ref existing) = st.pending_key {
                existing.clone()
            } else {
                let fresh = random_uuid_v4();
                st.pending_key = Some(fresh.clone());
                fresh
            }
        };

        let mut busy_guard = BusyGuard {
            accounts: &self.accounts,
            account_key: account_key.to_string(),
            active: true,
        };

        let result = consume_fn(&idempotency_key);
        let ok = result.get_bool("ok") == Some(true);
        let clear_key = if ok { true } else { is_settled_error(&result) };

        {
            let mut guard = self.accounts.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(st) = guard.get_mut(account_key) {
                if clear_key {
                    st.pending_key = None;
                }
                st.busy = false;
            }
        }
        busy_guard.disarm();

        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn reuses_idempotency_key_on_transient_failure_and_clears_on_success() {
        let coord = ResetCreditCoordinator::new();
        let seen_keys: RefCell<Vec<String>> = RefCell::new(Vec::new());

        let is_4xx = |r: &Json| {
            r.get_i64("status")
                .map(|s| (400..500).contains(&s))
                .unwrap_or(false)
        };

        // Transient 503 failure -> retains idempotency key
        let fail_res = coord.redeem(
            "codex",
            |key| {
                seen_keys.borrow_mut().push(key.to_string());
                json_obj! { "ok" => false, "status" => 503 }
            },
            is_4xx,
        );
        assert_eq!(fail_res.get_bool("ok"), Some(false));

        // Retry succeeds -> must reuse the exact same key
        let ok_res = coord.redeem(
            "codex",
            |key| {
                seen_keys.borrow_mut().push(key.to_string());
                json_obj! { "ok" => true }
            },
            is_4xx,
        );
        assert_eq!(ok_res.get_bool("ok"), Some(true));

        // Subsequent redemption -> must generate a fresh key
        let next_res = coord.redeem(
            "codex",
            |key| {
                seen_keys.borrow_mut().push(key.to_string());
                json_obj! { "ok" => true }
            },
            |_| true,
        );
        assert_eq!(next_res.get_bool("ok"), Some(true));

        let keys = seen_keys.borrow();
        assert_eq!(keys.len(), 3);
        assert_eq!(keys[0], keys[1]);
        assert_ne!(keys[1], keys[2]);
        assert_eq!(keys[0].len(), 36);
    }

    #[test]
    fn clears_idempotency_key_on_settled_error() {
        let coord = ResetCreditCoordinator::new();
        let mut keys = Vec::new();

        let err_res = coord.redeem(
            "acct-a",
            |key| {
                keys.push(key.to_string());
                json_obj! { "ok" => false, "status" => 409 }
            },
            |r| r.get_i64("status") == Some(409),
        );
        assert_eq!(err_res.get_bool("ok"), Some(false));

        let _ = coord.redeem(
            "acct-a",
            |key| {
                keys.push(key.to_string());
                json_obj! { "ok" => true }
            },
            |_| true,
        );
        assert_ne!(keys[0], keys[1]);
    }

    #[test]
    fn rejects_concurrent_redemption_for_same_account_only() {
        let coord = ResetCreditCoordinator::new();
        let outer = coord.redeem(
            "acct-1",
            |_key| {
                // Re-entrant claim on the same account is rejected immediately
                let dup = coord.redeem("acct-1", |_| json_obj! { "ok" => true }, |_| true);
                assert_eq!(dup.get_bool("ok"), Some(false));
                assert_eq!(
                    dup.get_str("error"),
                    Some("A reset claim is already in progress.")
                );

                // Different account is not blocked
                let other = coord.redeem("acct-2", |_| json_obj! { "ok" => true }, |_| true);
                assert_eq!(other.get_bool("ok"), Some(true));

                json_obj! { "ok" => true }
            },
            |_| true,
        );
        assert_eq!(outer.get_bool("ok"), Some(true));
    }

    #[test]
    fn unwind_clears_busy_flag_and_retains_pending_key() {
        let coord = ResetCreditCoordinator::new();
        let captured = Mutex::new(Vec::<String>::new());

        let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            coord.redeem(
                "acct-p",
                |key| {
                    captured.lock().unwrap().push(key.to_string());
                    panic!("simulated network unwind");
                },
                |_| true,
            )
        }));
        assert!(panic_res.is_err());

        // Account must no longer be busy and must reuse pending key
        let retry = coord.redeem(
            "acct-p",
            |key| {
                captured.lock().unwrap().push(key.to_string());
                json_obj! { "ok" => true }
            },
            |_| true,
        );
        assert_eq!(retry.get_bool("ok"), Some(true));
        let keys = captured.lock().unwrap();
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0], keys[1]);
    }
}
