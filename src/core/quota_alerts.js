// Keep account identifiers in memory only. Windows may show alerts on the lock screen.
function createQuotaAlerts() {
  const low = new Set();
  return function collect(providers, threshold) {
    if (!threshold) {
      low.clear();
      return null;
    }
    let count = 0;
    let lowest = Infinity;
    for (const provider of providers) {
      if (provider.status !== 'live') continue;
      for (const section of provider.sections || []) {
        for (const bucket of section.buckets || []) {
          const pct = bucket.remainingPct;
          if (bucket.unlimited || bucket.pendingSync || bucket.blockedBy ||
              !Number.isFinite(pct) || pct < 0 || pct > 100) continue;
          const key = JSON.stringify([provider.providerType || provider.id,
            provider.accountKey || provider.id, section.id, bucket.id]);
          if (pct > threshold) {
            low.delete(key);
          } else if (!low.has(key)) {
            low.add(key);
            count++;
            lowest = Math.min(lowest, pct);
          }
        }
      }
    }
    if (!count) return null;
    const remaining = lowest > 0 && lowest < 1 ? 'Less than 1%' : Math.ceil(lowest) + '%';
    return count === 1
      ? remaining + ' left on one quota. Open Usage Watch for details.'
      : count + ' quotas are running low. ' + remaining + ' left on the lowest.';
  };
}

module.exports = { createQuotaAlerts };
