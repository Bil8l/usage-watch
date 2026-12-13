#!/usr/bin/env node
const { QuotaEngine } = require('./engine');
const { formatResetCountdown } = require('./utils');

(async () => {
  const force = process.argv.includes('--force');
  const jsonOut = process.argv.includes('--json');
  const engine = new QuotaEngine();
  const snap = await engine.poll({ force });

  if (jsonOut) {
    console.log(JSON.stringify(snap, null, 2));
    return;
  }

  console.log(`Usage Watch probe (${snap.durationMs}ms) — ${snap.providers.length} provider(s) detected:\n`);
  for (const p of snap.providers) {
    const tag = p.status === 'live' ? 'LIVE' : `${p.status.toUpperCase()}${p.statusDetail ? ` (${p.statusDetail})` : ''}`;
    const act = snap.activity?.[p.id];
    const workTag = act && act.working ? `  ● WORKING${act.detail ? ` (${act.detail})` : ''}` : '';
    const ticket = p.resetCredits && p.resetCredits.available > 0
      ? (() => {
          const rc = p.resetCredits;
          const expMs = rc.expiresAt ? (new Date(rc.expiresAt).getTime() - Date.now()) : null;
          const expStr = rc.expiresAt ? formatResetCountdown(rc.expiresAt) : '';
          const expWarn = expMs !== null && Number.isFinite(expMs) && expMs <= 24 * 3600 * 1000;
          const parts = [`Reset ticket x${rc.available}`];
          if (rc.applicable > 0) parts.push('ready');
          if (expStr) parts.push(`${expWarn ? 'EXPIRING ' : ''}${expStr}`);
          return `  [${parts.join(' · ')}]`;
        })()
      : '';
    const subTag = p.subscription
      ? (p.subscription.status === 'past_due'
          ? '  [PAYMENT DUE]'
          : p.subscription.endsAt
            ? `  [${p.subscription.label} · ${formatResetCountdown(p.subscription.endsAt)} left]`
            : `  [${p.subscription.label}]`)
      : '';
    console.log(`[${p.name}] ${p.plan || ''}  <${tag}>${workTag}${ticket}${subTag}`);
    for (const s of p.sections) {
      if (s.label) console.log(`  ${s.label}`);
      for (const b of s.buckets) {
        const val = b.unlimited ? 'Unlimited' : (b.remainingPct !== null ? `${b.remainingPct}% left` : 'Active');
        const rst = b.resetAt ? `resets in ${formatResetCountdown(b.resetAt)}` : (b.rate?.compactEta ? `est ${b.rate.compactEta}` : '');
        const extra = [b.blockedBy, b.detail, b.rate?.shortNote].filter(Boolean).join(' · ');
        console.log(`    - ${b.label.padEnd(18)} ${val.padEnd(12)} ${rst.padEnd(18)} ${extra}`);
      }
    }
    console.log('');
  }
})();
