/**
 * Subscription & Payment-Due Resolver
 *
 * Normalizes provider subscription/billing-cycle metadata from live APIs and
 * optional user-configured renewal dates so the HUD can show:
 * - How much time remains in the current billing period / subscription
 * - Whether the plan auto-renews, ends/deactivates, or is in trial
 * - Immediate overdue / past-due payment alerts with HTTPS-validated invoice links
 *
 * Honest data only: never fabricates billing dates when neither the API nor
 * the user supplies one, and marks anniversary-derived dates as `estimated: true`.
 */

const { toIsoString, toTimestampMs, formatDurationMs } = require('./utils');

const SOON_THRESHOLD_MS = 5 * 24 * 3600 * 1000;
const URGENT_THRESHOLD_MS = 24 * 3600 * 1000;

const DEFAULT_BILLING_URLS = {
  antigravity: 'https://one.google.com/settings',
  claude: 'https://claude.ai/settings/billing',
  codex: 'https://chatgpt.com/#settings/Subscription',
  copilot: 'https://github.com/settings/billing',
  cursor: 'https://www.cursor.com/settings'
};

function sanitizeHttpsUrl(url) {
  if (typeof url !== 'string') return null;
  const trimmed = url.trim();
  if (!/^https:\/\//i.test(trimmed)) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== 'https:') return null;
    return parsed.toString();
  } catch {
    return null;
  }
}

function daysInUtcMonth(year, monthIndex) {
  return new Date(Date.UTC(year, monthIndex + 1, 0)).getUTCDate();
}

function addUtcMonthsClamped(date, months, anchorDay = null) {
  const day = anchorDay !== null ? anchorDay : date.getUTCDate();
  const totalMonths = date.getUTCFullYear() * 12 + date.getUTCMonth() + months;
  const targetYear = Math.floor(totalMonths / 12);
  const targetMonth = ((totalMonths % 12) + 12) % 12;
  const clampedDay = Math.min(day, daysInUtcMonth(targetYear, targetMonth));
  return new Date(Date.UTC(
    targetYear,
    targetMonth,
    clampedDay,
    date.getUTCHours(),
    date.getUTCMinutes(),
    date.getUTCSeconds(),
    date.getUTCMilliseconds()
  ));
}

function addUtcYearsClamped(date, years, anchorDay = null) {
  return addUtcMonthsClamped(date, years * 12, anchorDay);
}

/**
 * Given a subscription start timestamp (e.g. Stripe `subscription_created_at`),
 * finds the next monthly anniversary strictly after `now` (and the start of
 * that current billing period). Clamps day 29-31 to month end like Stripe.
 */
function computeMonthlyAnniversaryWindow(createdIso, now = Date.now()) {
  const startMs = toTimestampMs(createdIso);
  if (!startMs) return null;
  const anchor = new Date(startMs);
  const anchorDay = anchor.getUTCDate();

  let offset = 1;
  // Jump close to `now` in O(1) instead of looping many months
  const nowDate = new Date(now);
  const approxMonths = (nowDate.getUTCFullYear() - anchor.getUTCFullYear()) * 12
    + (nowDate.getUTCMonth() - anchor.getUTCMonth());
  if (approxMonths > 1) offset = approxMonths;

  let next = addUtcMonthsClamped(anchor, offset, anchorDay);
  while (next.getTime() <= now) {
    offset += 1;
    next = addUtcMonthsClamped(anchor, offset, anchorDay);
  }
  const prev = addUtcMonthsClamped(anchor, offset - 1, anchorDay);
  return {
    periodStart: prev.toISOString(),
    endsAt: next.toISOString()
  };
}

/**
 * Parse a local `YYYY-MM-DD` due date into the end of that day in UTC (or local
 * end-of-day) and advance recurring cycles once the date has cleanly passed.
 */
function resolveManualDateWindow(manualCfg, now = Date.now()) {
  if (!manualCfg || typeof manualCfg.dueDate !== 'string') return null;
  const m = manualCfg.dueDate.trim().match(/^(\d{4})-(\d{2})-(\d{2})$/);
  if (!m) return null;

  const year = Number(m[1]);
  const month = Number(m[2]) - 1;
  const day = Number(m[3]);
  if (month < 0 || month > 11 || day < 1 || day > 31) return null;

  const cycle = ['monthly', 'yearly', 'once'].includes(manualCfg.cycle) ? manualCfg.cycle : 'monthly';
  const autoRenew = cycle === 'once' ? false : (manualCfg.autoRenew !== false);

  // Anchor at end of the configured calendar day (23:59:59 UTC) so "today" stays active all day
  let anchor = new Date(Date.UTC(year, month, day, 23, 59, 59, 0));
  if (Number.isNaN(anchor.getTime())) return null;
  // Guard against rolled-over invalid dates like 2026-02-31
  if (anchor.getUTCFullYear() !== year || anchor.getUTCMonth() !== month || anchor.getUTCDate() !== day) {
    return null;
  }

  let end = anchor;
  if (autoRenew && end.getTime() <= now) {
    const anchorDay = day;
    let step = 1;
    if (cycle === 'monthly') {
      const nowDate = new Date(now);
      const approx = (nowDate.getUTCFullYear() - year) * 12 + (nowDate.getUTCMonth() - month);
      if (approx > 1) step = approx;
      end = addUtcMonthsClamped(anchor, step, anchorDay);
      while (end.getTime() <= now) {
        step += 1;
        end = addUtcMonthsClamped(anchor, step, anchorDay);
      }
    } else if (cycle === 'yearly') {
      const nowDate = new Date(now);
      const approx = nowDate.getUTCFullYear() - year;
      if (approx > 1) step = approx;
      end = addUtcYearsClamped(anchor, step, anchorDay);
      while (end.getTime() <= now) {
        step += 1;
        end = addUtcYearsClamped(anchor, step, anchorDay);
      }
    }
  }

  let periodStart = null;
  if (cycle === 'monthly') {
    periodStart = addUtcMonthsClamped(end, -1, day).toISOString();
  } else if (cycle === 'yearly') {
    periodStart = addUtcYearsClamped(end, -1, day).toISOString();
  }

  const ended = end.getTime() <= now;
  return {
    status: ended ? 'expired' : (autoRenew ? 'active' : 'canceling'),
    endsAt: end.toISOString(),
    periodStart,
    billingPeriod: cycle,
    willRenew: autoRenew,
    estimated: false,
    source: 'manual'
  };
}

function inferBillingPeriodFromSpan(periodStartIso, endsAtIso) {
  const startMs = toTimestampMs(periodStartIso);
  const endMs = toTimestampMs(endsAtIso);
  if (!startMs || !endMs || endMs <= startMs) return null;
  const days = (endMs - startMs) / (24 * 3600 * 1000);
  if (days >= 6 && days <= 8) return 'weekly';
  if (days >= 27 && days <= 33) return 'monthly';
  if (days >= 355 && days <= 375) return 'yearly';
  return null;
}

function formatShortMonthDay(iso) {
  if (!iso) return '';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '';
  return d.toLocaleDateString('en-US', { month: 'short', day: 'numeric', timeZone: 'UTC' });
}

function formatFullDate(iso) {
  if (!iso) return '';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '';
  return d.toLocaleDateString('en-US', { month: 'short', day: 'numeric', year: 'numeric', timeZone: 'UTC' });
}

function formatCycleWord(billingPeriod) {
  if (billingPeriod === 'weekly') return 'Weekly';
  if (billingPeriod === 'monthly') return 'Monthly';
  if (billingPeriod === 'yearly') return 'Yearly';
  if (billingPeriod === 'once') return 'One-time';
  return '';
}

/**
 * Compute final urgency, remainingMs, HUD label, and tooltip detail on a
 * normalized subscription descriptor.
 */
function finalizeSubscription(raw, providerId = null, now = Date.now()) {
  if (!raw || typeof raw !== 'object') return null;

  const endsAt = toIsoString(raw.endsAt);
  const periodStart = toIsoString(raw.periodStart);
  const gracePeriodEnd = toIsoString(raw.gracePeriodEnd);
  const endsMs = endsAt ? toTimestampMs(endsAt) : null;
  const startMs = periodStart ? toTimestampMs(periodStart) : null;
  const remainingMs = endsMs !== null ? (endsMs - now) : null;

  let status = raw.status || 'active';
  if (status !== 'past_due' && status !== 'expired' && remainingMs !== null && remainingMs <= 0) {
    status = 'expired';
  }

  const willRenew = typeof raw.willRenew === 'boolean' ? raw.willRenew : null;
  const billingPeriod = raw.billingPeriod || inferBillingPeriodFromSpan(periodStart, endsAt);
  const estimated = Boolean(raw.estimated);
  const source = raw.source === 'manual' ? 'manual' : 'api';
  const actionUrl = sanitizeHttpsUrl(raw.actionUrl) || DEFAULT_BILLING_URLS[providerId] || null;

  let urgency = 'normal';
  if (status === 'past_due' || status === 'expired') {
    urgency = 'overdue';
  } else if (remainingMs !== null && remainingMs <= URGENT_THRESHOLD_MS) {
    urgency = 'urgent';
  } else if (remainingMs !== null && remainingMs <= SOON_THRESHOLD_MS) {
    urgency = 'soon';
  }

  let periodPctRemaining = null;
  if (startMs !== null && endsMs !== null && endsMs > startMs) {
    const clamped = Math.max(0, Math.min(endsMs - startMs, endsMs - now));
    periodPctRemaining = Math.round((clamped / (endsMs - startMs)) * 1000) / 10;
  }

  const shortDate = formatShortMonthDay(endsAt);
  const fullDate = formatFullDate(endsAt);
  const cycleWord = formatCycleWord(billingPeriod);
  const prefix = estimated ? '~' : '';

  let label = '';
  let detailParts = [];

  if (status === 'past_due') {
    label = 'Payment due';
    detailParts.push('Subscription payment is overdue');
    if (gracePeriodEnd) {
      const graceLeft = toTimestampMs(gracePeriodEnd) - now;
      if (graceLeft > 0) {
        detailParts.push(`Grace period ends in ${formatDurationMs(graceLeft)}`);
      }
    }
    if (actionUrl) detailParts.push('Click Pay to resolve billing');
  } else if (status === 'expired') {
    label = shortDate ? `Ended ${shortDate}` : 'Subscription ended';
    detailParts.push(fullDate ? `Subscription ended on ${fullDate}` : 'Subscription has ended');
  } else if (status === 'trialing') {
    label = shortDate ? `Trial ${shortDate}` : 'Trial active';
    if (fullDate) detailParts.push(`Trial ends ${fullDate}`);
  } else if (status === 'canceling' || willRenew === false) {
    label = shortDate ? `Ends ${shortDate}` : 'Canceled';
    if (fullDate) detailParts.push(`Canceled · access ends ${fullDate} (won't renew)`);
  } else if (willRenew === true) {
    label = shortDate ? `${prefix}Renews ${shortDate}` : 'Auto-renews';
    if (fullDate) {
      detailParts.push(estimated
        ? `Est. auto-renewal ${fullDate} (active card)`
        : `Auto-renews ${fullDate} (card will be billed)`);
    }
  } else {
    label = shortDate ? `${prefix}Period ${shortDate}` : 'Billing period';
    if (fullDate) detailParts.push(`Current period ends ${fullDate}`);
  }

  if (status !== 'past_due' && status !== 'expired' && remainingMs !== null && remainingMs > 0) {
    detailParts.push(`${formatDurationMs(remainingMs)} left`);
  }
  if (cycleWord) detailParts.push(cycleWord);
  if (periodPctRemaining !== null && status !== 'past_due' && status !== 'expired') {
    detailParts.push(`${Math.round(periodPctRemaining)}% of cycle left`);
  }
  if (raw.detailNote) detailParts.push(raw.detailNote);
  if (source === 'manual') detailParts.push('Manual date');
  else if (estimated) detailParts.push('Override in Settings if annual');

  return {
    status,
    endsAt,
    periodStart,
    gracePeriodEnd,
    billingPeriod,
    willRenew,
    estimated,
    source,
    urgency,
    remainingMs,
    periodPctRemaining,
    actionUrl,
    label,
    detail: detailParts.join(' · ')
  };
}

/**
 * Merge API-detected subscription info with optional per-provider manual
 * overrides from config.json.
 *
 * Precedence:
 * 1. API `past_due` always wins (so overdue invoices are never masked).
 * 2. Manual user-configured due date overrides active/estimated API dates (or
 *    fills in providers whose API does not expose billing dates).
 * 3. API-detected subscription cycle / renewal / expiration date.
 */
function resolveProviderSubscription(providerId, apiSub, manualCfg, now = Date.now()) {
  if (apiSub && apiSub.status === 'past_due') {
    return finalizeSubscription(apiSub, providerId, now);
  }

  const manualWin = resolveManualDateWindow(manualCfg, now);
  if (manualWin) {
    return finalizeSubscription({
      ...manualWin,
      actionUrl: apiSub?.actionUrl || DEFAULT_BILLING_URLS[providerId] || null
    }, providerId, now);
  }

  if (apiSub) {
    return finalizeSubscription(apiSub, providerId, now);
  }

  return null;
}

function annotateProviderSubscriptions(providers, cfg, now = Date.now()) {
  if (!Array.isArray(providers)) return providers;
  const countByType = new Map();
  for (const prov of providers) {
    if (!prov) continue;
    const t = prov.providerType || prov.id;
    countByType.set(t, (countByType.get(t) || 0) + 1);
  }
  for (const prov of providers) {
    if (!prov || !prov.id) continue;
    const baseId = prov.providerType || prov.id;
    const acctSubKey = prov.accountKey ? `${baseId}:${prov.accountKey}` : null;
    const hasMultiple = (countByType.get(baseId) || 0) > 1;
    // Never bleed a provider-level manual date onto other accounts when a provider has multiple accounts
    const providerManual = (!hasMultiple || prov.id === baseId)
      ? (cfg?.providers?.[baseId]?.subscription || null)
      : null;
    const manualCfg = (acctSubKey && cfg?.accountSubscriptions?.[acctSubKey])
      || providerManual
      || null;
    prov.subscription = resolveProviderSubscription(baseId, prov.subscription || null, manualCfg, now);
  }
  return providers;
}

module.exports = {
  SOON_THRESHOLD_MS,
  URGENT_THRESHOLD_MS,
  DEFAULT_BILLING_URLS,
  sanitizeHttpsUrl,
  addUtcMonthsClamped,
  computeMonthlyAnniversaryWindow,
  resolveManualDateWindow,
  inferBillingPeriodFromSpan,
  finalizeSubscription,
  resolveProviderSubscription,
  annotateProviderSubscriptions
};
