/**
 * Reset Credit Coordinator (modeled on pingdotgg/t3code's ResetCreditCoordinator)
 *
 * - Serializes reset credit redemptions per account so double-clicks cannot double-spend.
 * - Reuses the same idempotency key across transient network/timeout retries until a
 *   settled outcome is confirmed, preventing duplicate redemptions.
 */

const crypto = require('crypto');

class ResetCreditCoordinator {
  constructor() {
    this.accounts = new Map();
  }

  getState(accountKey) {
    let st = this.accounts.get(accountKey);
    if (!st) {
      st = { busy: false, pendingKey: null };
      this.accounts.set(accountKey, st);
    }
    return st;
  }

  async redeem(accountKey, consumeFn, isSettledError = () => true) {
    const st = this.getState(accountKey);
    if (st.busy) {
      return { ok: false, error: 'A reset claim is already in progress.' };
    }

    st.busy = true;
    try {
      const idempotencyKey = st.pendingKey || (crypto.randomUUID ? crypto.randomUUID() : crypto.randomBytes(16).toString('hex'));
      st.pendingKey = idempotencyKey;

      const result = await consumeFn(idempotencyKey);
      if (result && result.ok) {
        st.pendingKey = null;
        return result;
      }

      if (isSettledError(result)) {
        st.pendingKey = null;
      }
      return result;
    } catch (err) {
      // Unsettled network exception: retain pendingKey for safe idempotent retry
      return { ok: false, error: err && err.message ? err.message : 'Claim request failed.' };
    } finally {
      st.busy = false;
    }
  }
}

module.exports = { ResetCreditCoordinator };
