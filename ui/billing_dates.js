// Shared by the billing editor and the main process. A manual date has no
// payment time. Compare calendar days in the user's locale, independent of DST.
function calendarDay(now = Date.now()) {
  const local = new Date(now);
  return Date.UTC(local.getFullYear(), local.getMonth(), local.getDate());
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

function resolveManualDateWindow(config, now = Date.now()) {
  if (!config) return null;
  const cycle = ['monthly', 'yearly', 'once'].includes(config.cycle) ? config.cycle : 'monthly';
  const purchased = cycle !== 'once' && Boolean(config.purchaseDate);
  const input = purchased ? config.purchaseDate : config.dueDate;
  if (typeof input !== 'string' || !/^\d{4}-\d{2}-\d{2}$/.test(input)) return null;
  const anchor = new Date(input + 'T23:59:59Z');
  if (!Number.isFinite(anchor.getTime()) || anchor.toISOString().slice(0, 10) !== input) return null;

  const today = calendarDay(now);
  const months = cycle === 'yearly' ? 12 : 1;
  const autoRenew = cycle !== 'once' && config.autoRenew !== false;
  // A purchase always covers one full cycle, even with renewal switched off.
  let offset = purchased ? months : 0;
  if (autoRenew) {
    const current = new Date(today);
    const elapsed = (current.getUTCFullYear() - anchor.getUTCFullYear()) * 12 +
      current.getUTCMonth() - anchor.getUTCMonth();
    offset = Math.max(offset, Math.floor(elapsed / months) * months);
    if (addUtcMonthsClamped(anchor, offset).getTime() < today) offset += months;
  }
  const end = addUtcMonthsClamped(anchor, offset);
  return {
    status: end.getTime() < today ? 'expired' : (autoRenew ? 'active' : 'canceling'),
    endsAt: end.toISOString(),
    periodStart: cycle === 'once' ? null : addUtcMonthsClamped(anchor, offset - months).toISOString(),
    billingPeriod: cycle,
    willRenew: autoRenew,
    estimated: false,
    source: 'manual'
  };
}

if (typeof module !== 'undefined') {
  module.exports = { calendarDay, addUtcMonthsClamped, resolveManualDateWindow };
}
