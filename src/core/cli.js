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
      ? `  [Reset ticket x${p.resetCredits.available}${p.resetCredits.applicable > 0 ? ', ready' : ''}]`
      : '';
    console.log(`[${p.name}] ${p.plan}  <${tag}>${workTag}${ticket}`);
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
