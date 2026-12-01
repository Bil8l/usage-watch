/**
 * Perfect Rate Calculator & Local Burn-Rate Tracker
 *
 * Computes ideal pacing markers ("Perfect Rate") and window divisions for timed
 * quota windows (3h, 5h, Weekly 7-part, Monthly 4-part, and custom windows),
 * plus observed consumption-rate depletion estimates for untimed or custom-limit
 * bars using lightweight local-only polling history.
 */

const path = require('path');
const { CACHE_DIR } = require('./config');
const { readJsonSafe, writeJsonSafe } = require('./utils');

const MAX_SAMPLES_PER_BUCKET = 64;
const MAX_SAMPLE_AGE_MS = 14 * 24 * 3600 * 1000;
const MIN_RECORD_INTERVAL_MS = 60 * 1000;
const MIN_RATE_SPAN_MS = 60 * 1000;
const MIN_RATE_DROP_PCT = 0.2;
const REFILL_JUMP_PCT = 5;

function round1(n) {
  return Math.round(n * 10) / 10;
}

function round2(n) {
  return Math.round(n * 100) / 100;
}

function clamp(n, min, max) {
  return Math.max(min, Math.min(max, n));
}

function formatCompactPct(val) {
  if (val === null || val === undefined || !Number.isFinite(val)) return '--';
  const r = round1(val);
  return Number.isInteger(r) ? `${r}` : r.toFixed(1);
}

function formatDurationHours(hours) {
  if (!Number.isFinite(hours) || hours < 0) return '';
  const totalMin = Math.round(hours * 60);
  if (totalMin < 1) return '<1m';
  if (totalMin < 60) return `${totalMin}m`;
  const totalHours = Math.floor(totalMin / 60);
  const mins = totalMin % 60;
  if (totalHours < 24) {
    return mins > 0 ? `${totalHours}h ${mins}m` : `${totalHours}h`;
  }
  const days = Math.floor(totalHours / 24);
  const remHours = totalHours % 24;
  if (days > 60) return '>60d';
  return remHours > 0 ? `${days}d ${remHours}h` : `${days}d`;
}

function formatBurnRate(pctPerHour, windowSeconds = 0) {
  if (!Number.isFinite(pctPerHour) || pctPerHour <= 0) return '';
  if (windowSeconds >= 5 * 86400 || pctPerHour < 0.8) {
    const perDay = pctPerHour * 24;
    return `${perDay >= 10 ? Math.round(perDay) : round1(perDay)}%/d`;
  }
  return `${pctPerHour >= 10 ? Math.round(pctPerHour) : round1(pctPerHour)}%/h`;
}

/**
 * Determine clean equal-part division count for a quota window:
 * - Weekly (7d) -> 7 parts (1 day per part)
 * - 5h Window -> 5 parts (1 hour per part)
 * - 3h Window -> 3 parts (1 hour per part)
 * - Monthly (~30d) -> 4 parts (~1 week per part)
 * - Custom windows -> clean integer count matching hours/days/weeks
 */
function computeDivisions(windowSeconds) {
  if (typeof windowSeconds !== 'number' || !Number.isFinite(windowSeconds) || windowSeconds <= 0) {
    return null;
  }
  const hours = windowSeconds / 3600;
  const days = windowSeconds / 86400;

  if (hours <= 1.2) return 4;
  if (hours <= 8.5) return Math.max(2, Math.min(8, Math.round(hours)));
  if (hours <= 36) return 4;
  if (days <= 10.5) return Math.max(2, Math.min(10, Math.round(days)));
  if (days <= 21) return Math.max(2, Math.round(days / 7));
  return 4;
}

function computeObservedBurn(samples, currentRem, now) {
  if (!Array.isArray(samples) || samples.length === 0) return null;

  // Walk backward to find the earliest sample in the current unbroken depletion cycle
  let earliest = null;
  let prevRem = currentRem;
  for (let i = samples.length - 1; i >= 0; i -= 1) {
    const s = samples[i];
    if (!s || !Number.isFinite(s.t) || !Number.isFinite(s.rem)) continue;
    if (s.t >= now) continue;
    // If quota refilled between s and prevRem, stop before the refill
    if (prevRem > s.rem + REFILL_JUMP_PCT) break;
    earliest = s;
    prevRem = s.rem;
  }

  if (!earliest) return null;
  const dtMs = now - earliest.t;
  const drop = earliest.rem - currentRem;
  if (dtMs < MIN_RATE_SPAN_MS || drop < MIN_RATE_DROP_PCT) return null;

  return {
    burnPctPerHour: drop / (dtMs / 3600_000),
    spanMs: dtMs,
    dropPct: drop
  };
}

function computePerfectRate(bucket, historySamples = [], now = Date.now()) {
  if (!bucket || typeof bucket !== 'object') return null;
  if (bucket.unlimited || bucket.pendingSync) return null;
  if (bucket.remainingPct === null || bucket.remainingPct === undefined) return null;

  const remainingPct = clamp(Number(bucket.remainingPct), 0, 100);
  if (!Number.isFinite(remainingPct)) return null;

  const usedPct = (bucket.usedPct !== null && bucket.usedPct !== undefined && Number.isFinite(Number(bucket.usedPct)))
    ? clamp(Number(bucket.usedPct), 0, 100)
    : round1(100 - remainingPct);

  const windowSeconds = (typeof bucket.windowSeconds === 'number' && Number.isFinite(bucket.windowSeconds) && bucket.windowSeconds > 0)
    ? bucket.windowSeconds
    : null;
  const resetMs = bucket.resetAt ? new Date(bucket.resetAt).getTime() : NaN;
  const hasValidReset = Number.isFinite(resetMs);
  const hasTimedWindow = Boolean(windowSeconds && hasValidReset);

  if (hasTimedWindow) {
    const windowMs = windowSeconds * 1000;
    const timeRemainingMs = clamp(resetMs - now, 0, windowMs);
    const timeElapsedMs = Math.max(0, windowMs - timeRemainingMs);
    const idealRemainingPct = round1((timeRemainingMs / windowMs) * 100);
    const idealUsedPct = round1(100 - idealRemainingPct);
    const deltaPct = round1(remainingPct - idealRemainingPct);
    const divisions = computeDivisions(windowSeconds);
    const idealBurnPctPerHour = 100 / (windowSeconds / 3600);

    const windowBurnPctPerHour = (usedPct > 0 && timeElapsedMs >= MIN_RATE_SPAN_MS)
      ? (usedPct / (timeElapsedMs / 3600_000))
      : null;
    const observed = computeObservedBurn(historySamples, remainingPct, now);
    const burnPctPerHour = windowBurnPctPerHour || observed?.burnPctPerHour || null;

    let paceRatio = 0;
    if (idealUsedPct >= 0.5 && usedPct > 0) {
      paceRatio = round2(usedPct / idealUsedPct);
    } else if (burnPctPerHour && idealBurnPctPerHour > 0) {
      paceRatio = round2(burnPctPerHour / idealBurnPctPerHour);
    }

    let estHoursToEmpty = null;
    let estEmptyAt = null;
    let projectedRemainingAtReset = remainingPct;
    let exhaustsBeforeReset = false;

    if (remainingPct <= 0) {
      estHoursToEmpty = 0;
      projectedRemainingAtReset = 0;
    } else if (burnPctPerHour && burnPctPerHour > 0) {
      estHoursToEmpty = round2(remainingPct / burnPctPerHour);
      const estEmptyMs = now + estHoursToEmpty * 3600_000;
      estEmptyAt = new Date(estEmptyMs).toISOString();
      projectedRemainingAtReset = round1(Math.max(0, remainingPct - burnPctPerHour * (timeRemainingMs / 3600_000)));
      exhaustsBeforeReset = estEmptyMs < (resetMs - 60_000);
    }

    let paceStatus = 'on_pace';
    if (remainingPct <= 0) {
      paceStatus = 'exhausted';
    } else if (exhaustsBeforeReset && (deltaPct <= -3 || paceRatio >= 1.12)) {
      paceStatus = 'fast';
    } else if (deltaPct >= 5) {
      paceStatus = 'ahead';
    }

    const idealText = `${formatCompactPct(idealRemainingPct)}% left`;
    let shortNote = null;
    let summary = '';

    if (paceStatus === 'exhausted') {
      summary = `Perfect rate: ${idealText} · Limit reached`;
    } else if (paceStatus === 'fast' && estHoursToEmpty !== null) {
      const dur = formatDurationHours(estHoursToEmpty);
      const ratioStr = paceRatio > 0 ? `${paceRatio.toFixed(1)}×` : 'fast';
      shortNote = `~${dur} at pace (${ratioStr})`;
      summary = `Perfect rate: ${idealText} · ${ratioStr} pace (${formatBurnRate(burnPctPerHour, windowSeconds)}) · Est. empty in ~${dur}`;
    } else if (burnPctPerHour && burnPctPerHour > 0) {
      const tag = paceStatus === 'ahead' ? `+${Math.round(deltaPct)}% headroom` : 'On pace';
      shortNote = `${tag} · ~${Math.round(projectedRemainingAtReset)}% at reset`;
      summary = `Perfect rate: ${idealText} · ${tag} (${formatBurnRate(burnPctPerHour, windowSeconds)}) · ~${Math.round(projectedRemainingAtReset)}% left at reset`;
    } else {
      shortNote = idealUsedPct >= 3 ? `+${Math.round(idealUsedPct)}% headroom` : null;
      summary = `Perfect rate: ${idealText} · On pace`;
    }

    return {
      mode: 'timed',
      windowSeconds,
      divisions,
      idealRemainingPct,
      idealUsedPct,
      deltaPct,
      paceStatus,
      paceRatio,
      burnPctPerHour: burnPctPerHour ? round2(burnPctPerHour) : null,
      idealBurnPctPerHour: round2(idealBurnPctPerHour),
      estHoursToEmpty,
      estEmptyAt,
      projectedRemainingAtReset,
      exhaustsBeforeReset,
      shortNote,
      summary,
      compactEta: null
    };
  }

  // Untimed or custom limit without known window length: estimate depletion from observed consumption
  if (remainingPct <= 0) {
    return {
      mode: 'untimed',
      windowSeconds: null,
      divisions: null,
      idealRemainingPct: null,
      idealUsedPct: null,
      deltaPct: null,
      paceStatus: 'exhausted',
      paceRatio: null,
      burnPctPerHour: null,
      idealBurnPctPerHour: null,
      estHoursToEmpty: 0,
      estEmptyAt: null,
      projectedRemainingAtReset: null,
      exhaustsBeforeReset: false,
      shortNote: 'Limit reached',
      summary: 'Usage limit reached',
      compactEta: null
    };
  }

  const observed = computeObservedBurn(historySamples, remainingPct, now);
  if (observed && observed.burnPctPerHour > 0) {
    const burnPctPerHour = observed.burnPctPerHour;
    const estHoursToEmpty = round2(remainingPct / burnPctPerHour);
    const estEmptyMs = now + estHoursToEmpty * 3600_000;
    const estEmptyAt = new Date(estEmptyMs).toISOString();
    const exhaustsBeforeReset = hasValidReset ? estEmptyMs < (resetMs - 60_000) : false;
    const dur = formatDurationHours(estHoursToEmpty);
    const rateStr = formatBurnRate(burnPctPerHour, 0);
    const paceStatus = (exhaustsBeforeReset || estHoursToEmpty < 2) ? 'fast' : 'untimed';

    return {
      mode: 'untimed',
      windowSeconds: null,
      divisions: null,
      idealRemainingPct: null,
      idealUsedPct: null,
      deltaPct: null,
      paceStatus,
      paceRatio: null,
      burnPctPerHour: round2(burnPctPerHour),
      idealBurnPctPerHour: null,
      estHoursToEmpty,
      estEmptyAt,
      projectedRemainingAtReset: null,
      exhaustsBeforeReset,
      shortNote: `Est. ~${dur} left (${rateStr})`,
      summary: `Current rate: ${rateStr} · Est. empty in ~${dur}`,
      compactEta: hasValidReset ? null : `~${dur}`
    };
  }

  return {
    mode: 'untimed',
    windowSeconds: null,
    divisions: null,
    idealRemainingPct: null,
    idealUsedPct: null,
    deltaPct: null,
    paceStatus: 'untimed',
    paceRatio: null,
    burnPctPerHour: null,
    idealBurnPctPerHour: null,
    estHoursToEmpty: null,
    estEmptyAt: null,
    projectedRemainingAtReset: null,
    exhaustsBeforeReset: false,
    shortNote: null,
    summary: 'Estimating depletion from live usage',
    compactEta: null
  };
}

class RateTracker {
  constructor(opts = {}) {
    this.cacheDir = opts.cacheDir || CACHE_DIR;
    this.historyPath = opts.historyPath || path.join(this.cacheDir, 'usage_history.json');
    this.history = null;
  }

  load() {
    if (this.history) return this.history;
    const raw = readJsonSafe(this.historyPath);
    this.history = (raw && typeof raw === 'object' && raw.buckets && typeof raw.buckets === 'object')
      ? raw.buckets
      : {};
    return this.history;
  }

  save() {
    if (!this.history) return;
    writeJsonSafe(this.historyPath, { version: 1, buckets: this.history }, 0o600);
  }

  recordSample(key, remainingPct, now = Date.now()) {
    const store = this.load();
    const list = Array.isArray(store[key]) ? store[key] : [];
    const cutoff = now - MAX_SAMPLE_AGE_MS;

    let pruned = list.filter((s) => s && Number.isFinite(s.t) && Number.isFinite(s.rem) && s.t >= cutoff);
    const last = pruned[pruned.length - 1];

    // If quota refilled (new window started), reset history for this bucket
    if (last && remainingPct > last.rem + REFILL_JUMP_PCT) {
      pruned = [{ t: now, rem: remainingPct }];
      store[key] = pruned;
      return { samples: pruned, dirty: true };
    }

    const changed = !last || Math.abs(last.rem - remainingPct) >= 0.05;
    const enoughTime = !last || (now - last.t) >= MIN_RECORD_INTERVAL_MS;

    if (!last || (changed && (now - last.t) >= 10_000) || enoughTime) {
      // Avoid duplicate flat samples back-to-back beyond keeping an anchor & latest point
      if (pruned.length >= 2 && !changed) {
        const prev = pruned[pruned.length - 2];
        if (Math.abs(prev.rem - last.rem) < 0.05) {
          pruned[pruned.length - 1] = { t: now, rem: remainingPct };
          store[key] = pruned;
          return { samples: pruned, dirty: true };
        }
      }
      pruned.push({ t: now, rem: remainingPct });
      if (pruned.length > MAX_SAMPLES_PER_BUCKET) {
        // Keep earliest anchor sample + most recent samples
        pruned = [pruned[0], ...pruned.slice(-(MAX_SAMPLES_PER_BUCKET - 1))];
      }
      store[key] = pruned;
      return { samples: pruned, dirty: true };
    }

    store[key] = pruned;
    return { samples: pruned, dirty: false };
  }

  annotateProviders(providers, now = Date.now()) {
    if (!Array.isArray(providers)) return providers;
    let dirty = false;

    for (const prov of providers) {
      if (!prov || !Array.isArray(prov.sections)) continue;
      const shouldRecord = prov.status === 'live';

      for (const sec of prov.sections) {
        if (!sec || !Array.isArray(sec.buckets)) continue;
        for (const bucket of sec.buckets) {
          if (!bucket || bucket.unlimited || bucket.pendingSync || bucket.remainingPct === null || bucket.remainingPct === undefined) {
            continue;
          }
          const key = `${prov.id}:${bucket.id}`;
          let samples;
          if (shouldRecord) {
            const res = this.recordSample(key, Number(bucket.remainingPct), now);
            samples = res.samples;
            if (res.dirty) dirty = true;
          } else {
            const store = this.load();
            samples = Array.isArray(store[key]) ? store[key] : [];
          }
          bucket.rate = computePerfectRate(bucket, samples, now);
        }
      }
    }

    if (dirty) this.save();
    return providers;
  }
}

module.exports = {
  RateTracker,
  computePerfectRate,
  computeDivisions,
  computeObservedBurn,
  formatDurationHours,
  formatBurnRate
};
