import { useState, useMemo, useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "./Button";
import { Modal } from "./Modal";

type ScheduleType = "interval_min" | "interval_hour" | "daily" | "weekday" | "weekly" | "monthly" | "custom";

interface ScheduleModalProps {
  isOpen: boolean;
  title: string;
  subtitle?: string;
  initialCron?: string;
  initialTz?: string;
  onSave: (cron: string, tz?: string) => void;
  onClose: () => void;
}

/** Common IANA timezones for the picker. */
const COMMON_TIMEZONES = [
  "UTC",
  "America/New_York",
  "America/Chicago",
  "America/Denver",
  "America/Los_Angeles",
  "America/Sao_Paulo",
  "Europe/London",
  "Europe/Berlin",
  "Europe/Paris",
  "Europe/Rome",
  "Europe/Moscow",
  "Asia/Dubai",
  "Asia/Kolkata",
  "Asia/Shanghai",
  "Asia/Tokyo",
  "Australia/Sydney",
  "Pacific/Auckland",
];

const HOURS = Array.from({ length: 24 }, (_, i) => i);
const MINUTES = [0, 5, 10, 15, 20, 30, 45];

const RE_DIGITS = /^\d+$/;
const RE_SINGLE_DIGIT = /^\d$/;
const RE_STEP = /^\*\/[1-9]\d*$/;

const CUSTOM_CRON_OPTS: string[][] = [
  ["*", "*/5", "*/10", "*/15", "*/30", ...Array.from({ length: 60 }, (_, i) => String(i))],
  ["*", "*/2", "*/4", "*/6", "*/12", ...Array.from({ length: 24 }, (_, i) => String(i))],
  ["*", ...Array.from({ length: 31 }, (_, i) => String(i + 1))],
  ["*", ...Array.from({ length: 12 }, (_, i) => String(i + 1))],
  ["*", "0", "1", "2", "3", "4", "5", "6", "1-5"],
];

/**
 * Pick the tab that can represent `cron` without losing any of its fields.
 *
 * Saving rebuilds the expression from the tab's own controls, so a field no
 * control covers (a month, or a day restriction on an interval) has to keep
 * the expression on the custom tab instead of being dropped.
 */
export function parseCronType(cron: string): { type: ScheduleType; min?: number; hour?: number; day?: number; weekday?: number; interval?: number } {
  const parts = cron.trim().split(/\s+/);
  if (parts.length !== 5) return { type: "custom" };
  const [m, h, dom, month, dow] = parts;
  if (month !== "*") return { type: "custom" };
  const everyDay = dom === "*" && dow === "*";
  if (RE_STEP.test(m) && h === "*" && everyDay) return { type: "interval_min", interval: +m.slice(2) };
  if (m === "0" && RE_STEP.test(h) && everyDay) return { type: "interval_hour", interval: +h.slice(2) };
  if (!RE_DIGITS.test(m) || !RE_DIGITS.test(h)) return { type: "custom" };
  const time = { hour: +h, min: +m };
  if (everyDay) return { type: "daily", ...time };
  if (RE_DIGITS.test(dom) && dow === "*") return { type: "monthly", ...time, day: +dom };
  if (dom === "*" && dow === "1-5") return { type: "weekday", ...time };
  if (dom === "*" && RE_SINGLE_DIGIT.test(dow)) return { type: "weekly", ...time, weekday: +dow === 0 ? 7 : +dow };
  return { type: "custom" };
}

/** Keep a value the presets do not list selectable, so a select never shows a different one. */
function withCurrent<T>(options: readonly T[], current: T): readonly T[] {
  return options.includes(current) ? options : [current, ...options];
}

/** Try to detect the browser's IANA timezone. */
function detectBrowserTimezone(): string {
  try {
    const tz = Intl.DateTimeFormat().resolvedOptions().timeZone;
    return tz || "UTC";
  } catch {
    return "UTC";
  }
}

function buildCronFrom(
  scheduleType: ScheduleType,
  intervalMin: number,
  intervalHour: number,
  hour: number,
  minute: number,
  weekday: number,
  monthDay: number,
  customCron: string,
): string {
  switch (scheduleType) {
    case "interval_min": return `*/${intervalMin} * * * *`;
    case "interval_hour": return `0 */${intervalHour} * * *`;
    case "daily": return `${minute} ${hour} * * *`;
    case "weekday": return `${minute} ${hour} * * 1-5`;
    case "weekly": return `${minute} ${hour} * * ${weekday === 7 ? 0 : weekday}`;
    case "monthly": return `${minute} ${hour} ${monthDay} * *`;
    case "custom": return customCron;
  }
}

function validateCronField(field: string, min: number, max: number): boolean {
  if (field === "*") return true;

  return field.split(",").every((part) => {
    if (!part) return false;

    const stepParts = part.split("/");
    if (stepParts.length > 2) return false;
    const [base, stepText] = stepParts;
    if (stepText !== undefined) {
      if (!RE_DIGITS.test(stepText) || Number(stepText) < 1) return false;
    }

    if (base === "*") return stepText !== undefined;

    const rangeParts = base.split("-");
    if (rangeParts.length > 2) return false;
    if (rangeParts.length === 2) {
      const [startText, endText] = rangeParts;
      if (!RE_DIGITS.test(startText) || !RE_DIGITS.test(endText)) return false;
      const start = Number(startText);
      const end = Number(endText);
      return start >= min && start <= max && end >= min && end <= max && start <= end;
    }

    if (!RE_DIGITS.test(base)) return false;
    const value = Number(base);
    return value >= min && value <= max;
  });
}

export function validateCron(cron: string): boolean {
  const parts = cron.trim().split(/\s+/);
  if (parts.length !== 5) return false;
  return (
    validateCronField(parts[0], 0, 59) &&
    validateCronField(parts[1], 0, 23) &&
    validateCronField(parts[2], 1, 31) &&
    validateCronField(parts[3], 1, 12) &&
    validateCronField(parts[4], 0, 7)
  );
}

export function ScheduleModal({ isOpen, title, subtitle, initialCron, initialTz, onSave, onClose }: ScheduleModalProps) {
  const { t } = useTranslation();

  const parsed = parseCronType(initialCron || "0 9 * * *");
  const detectedTz = initialTz || detectBrowserTimezone();
  const [timezone, setTimezone] = useState(detectedTz);

  const timezoneOptions = useMemo(
    () => (COMMON_TIMEZONES.includes(detectedTz) ? COMMON_TIMEZONES : [detectedTz, ...COMMON_TIMEZONES]),
    [detectedTz],
  );

  const [scheduleType, setScheduleType] = useState<ScheduleType>(parsed.type);
  const [intervalMin, setIntervalMin] = useState(parsed.type === "interval_min" ? (parsed.interval ?? 5) : 5);
  const [intervalHour, setIntervalHour] = useState(parsed.type === "interval_hour" ? (parsed.interval ?? 1) : 1);
  const [hour, setHour] = useState(parsed.hour ?? 9);
  const [minute, setMinute] = useState(parsed.min ?? 0);
  const [weekday, setWeekday] = useState(parsed.weekday ?? 1);
  const [monthDay, setMonthDay] = useState(parsed.day ?? 1);
  const [customCron, setCustomCron] = useState(initialCron || "0 9 * * *");

  const prevInitialCron = useRef(initialCron);
  useEffect(() => {
    if (prevInitialCron.current !== initialCron) {
      prevInitialCron.current = initialCron;
      const p = parseCronType(initialCron || "0 9 * * *");
      setScheduleType(p.type);
      setIntervalMin(p.type === "interval_min" ? (p.interval ?? 5) : 5);
      setIntervalHour(p.type === "interval_hour" ? (p.interval ?? 1) : 1);
      setHour(p.hour ?? 9);
      setMinute(p.min ?? 0);
      setWeekday(p.weekday ?? 1);
      setMonthDay(p.day ?? 1);
      setCustomCron(initialCron || "0 9 * * *");
    }
  }, [initialCron]);

  useEffect(() => {
    setTimezone(initialTz || detectBrowserTimezone());
  }, [initialTz]);

  const describeCron = (cron: string): string => {
    const parts = cron.trim().split(/\s+/);
    if (parts.length !== 5) return t("scheduler.cron_invalid");
    const { type, min = 0, hour: hr = 0, day, weekday: wd = 0, interval } = parseCronType(cron);
    const time = `${String(hr).padStart(2, "0")}:${String(min).padStart(2, "0")}`;
    const weekdays = [
      t("scheduler.weekday_sun"), t("scheduler.weekday_mon"), t("scheduler.weekday_tue"),
      t("scheduler.weekday_wed"), t("scheduler.weekday_thu"), t("scheduler.weekday_fri"),
      t("scheduler.weekday_sat"),
    ];
    switch (type) {
      case "interval_min": return t("scheduler.cron_every_n_min", { n: interval });
      case "interval_hour": return t("scheduler.cron_every_n_hour", { n: interval });
      case "daily": return t("scheduler.cron_daily", { time });
      case "weekday": return t("scheduler.cron_weekdays", { time });
      case "weekly": return t("scheduler.cron_weekly", { day: weekdays[wd % 7], time });
      case "monthly": return t("scheduler.cron_monthly", { dom: day, time });
      case "custom": return cron;
    }
  };

  const previewCron = buildCronFrom(scheduleType, intervalMin, intervalHour, hour, minute, weekday, monthDay, customCron);
  const cronValid = validateCron(previewCron);

  const types = useMemo<{ key: ScheduleType; label: string }[]>(
    () => [
      { key: "interval_min", label: t("scheduler.type_interval_min") },
      { key: "interval_hour", label: t("scheduler.type_interval_hour") },
      { key: "daily", label: t("scheduler.type_daily") },
      { key: "weekday", label: t("scheduler.type_weekday") },
      { key: "weekly", label: t("scheduler.type_weekly") },
      { key: "monthly", label: t("scheduler.type_monthly") },
      { key: "custom", label: t("scheduler.type_custom") },
    ],
    [t],
  );

  const sel = "h-9 rounded-lg border border-border-subtle bg-main px-2 text-sm outline-none focus:border-brand transition-colors";
  const num = "h-9 w-16 rounded-lg border border-border-subtle bg-main px-2 text-sm font-mono text-center outline-none focus:border-brand transition-colors";

  const timeSelect = (
    <div className="flex items-center gap-0.5">
      <select value={hour} onChange={e => setHour(+e.target.value)} className={sel}>
        {HOURS.map(h => <option key={h} value={h}>{String(h).padStart(2, "0")}</option>)}
      </select>
      <span className="text-text-dim font-bold">:</span>
      <select value={minute} onChange={e => setMinute(+e.target.value)} className={sel}>
        {withCurrent(MINUTES, minute).map(m => <option key={m} value={m}>{String(m).padStart(2, "0")}</option>)}
      </select>
    </div>
  );

  const wdShort = useMemo(
    () => [
      t("scheduler.weekday_short_mon"), t("scheduler.weekday_short_tue"),
      t("scheduler.weekday_short_wed"), t("scheduler.weekday_short_thu"),
      t("scheduler.weekday_short_fri"), t("scheduler.weekday_short_sat"),
      t("scheduler.weekday_short_sun"),
    ],
    [t],
  );

  const cronFieldHeaders = useMemo(
    () => [
      t("scheduler.field_min"), t("scheduler.field_hour"),
      t("scheduler.field_day"), t("scheduler.field_month"),
      t("scheduler.field_weekday"),
    ],
    [t],
  );

  // Use Modal (fixed overlay) rather than DrawerPanel (global push-slot)
  // so the picker can safely appear over another DrawerPanel without
  // competing for the single shared slot. The cron picker is opened
  // from inside other drawers — SchedulerPage's create-schedule form,
  // HandsPage's hand-detail panel, WorkflowsPage's per-row Schedule
  // button — and a nested DrawerPanel inside another DrawerPanel's
  // body cannot survive: as soon as the inner DrawerPanel pushes its
  // body into the slot, PushDrawer stops rendering the outer body,
  // which unmounts the inner DrawerPanel and tears the slot back down.
  // Fixed-overlay Modal sidesteps that entirely. Bug fix: #5247.
  //
  // `variant="panel-right"` reproduces the right-docked, dim-backdrop
  // shape the picker had as a DrawerPanel ("xl" size). The header is
  // still rendered inline so the optional subtitle can sit beneath the
  // title — Modal's built-in title bar only takes a string.
  //
  // zIndex=70 is needed because on <lg viewports PushDrawer renders the
  // hosting drawer as a `fixed inset-0 z-[55]` mobile overlay, and
  // Modal's default z-index of 50 would put this picker BEHIND that
  // drawer overlay — invisible to phone users. 70 sits above the
  // mobile drawer (55) and the OfflineBanner (60), and below the
  // notification dropdowns (z-[90]/z-[100]) and ConfirmDialog (z-[150])
  // so global dismissal flows still win. On lg+ the host drawer is a
  // flex `<aside>` (no fixed positioning), so any z-index ≥ 50 works.
  return (
    <Modal isOpen={isOpen} onClose={onClose} size="3xl" hideCloseButton variant="panel-right" zIndex={70}>
      <div className="p-5 pb-3 border-b border-border-subtle">
        <h3 id="schedule-modal-title" className="text-base font-black">{title}</h3>
          {subtitle && <p className="text-[11px] text-text-dim mt-0.5 truncate">{subtitle}</p>}
        </div>

        {/* Type tabs - segmented control style */}
        <div className="px-5 pb-4">
          <div className="flex rounded-xl bg-main p-0.5">
            {types.map(tp => (
              <button key={tp.key} onClick={() => setScheduleType(tp.key)}
                className={`flex-1 py-1.5 rounded-lg text-[11px] font-bold transition-colors duration-200 ${
                  scheduleType === tp.key
                    ? "bg-surface text-brand shadow-sm"
                    : "text-text-dim/60 hover:text-text-dim"
                }`}>
                {tp.label}
              </button>
            ))}
          </div>
        </div>

        {/* Config area - fixed height */}
        <div className="px-5 h-[88px] flex items-center">
          {scheduleType === "interval_min" && (
            <div className="flex items-center gap-2 text-sm">
              <span className="text-text-dim">{t("scheduler.every")}</span>
              <input type="number" min={1} max={59} value={intervalMin}
                aria-label={`${t("scheduler.every")} ${t("scheduler.minutes")}`}
                onChange={e => setIntervalMin(Math.max(1, Math.min(59, +e.target.value)))} className={num} />
              <span className="text-text-dim">{t("scheduler.minutes")}</span>
            </div>
          )}
          {scheduleType === "interval_hour" && (
            <div className="flex items-center gap-2 text-sm">
              <span className="text-text-dim">{t("scheduler.every")}</span>
              <input type="number" min={1} max={23} value={intervalHour}
                aria-label={`${t("scheduler.every")} ${t("scheduler.hours")}`}
                onChange={e => setIntervalHour(Math.max(1, Math.min(23, +e.target.value)))} className={num} />
              <span className="text-text-dim">{t("scheduler.hours")}</span>
            </div>
          )}
          {(scheduleType === "daily" || scheduleType === "weekday") && (
            <div className="flex items-center gap-2 text-sm">
              <span className="text-text-dim">{scheduleType === "weekday" ? t("scheduler.weekdays_at") : t("scheduler.daily_at")}</span>
              {timeSelect}
            </div>
          )}
          {scheduleType === "weekly" && (
            <div className="flex flex-col gap-3 w-full">
              <div className="flex justify-between">
                {wdShort.map((d, i) => (
                  <button key={i} onClick={() => setWeekday(i + 1)}
                    className={`w-8 h-8 rounded-full text-[11px] font-bold transition-colors ${
                      weekday === i + 1 ? "bg-brand text-white" : "text-text-dim hover:bg-main"
                    }`}>{d}</button>
                ))}
              </div>
              <div className="flex items-center gap-2 text-sm">
                <span className="text-text-dim">{t("scheduler.at")}</span>
                {timeSelect}
              </div>
            </div>
          )}
          {scheduleType === "monthly" && (
            <div className="flex items-center gap-2 text-sm">
              <span className="text-text-dim">{t("scheduler.every_month_on")}</span>
              <input type="number" min={1} max={28} value={monthDay}
                aria-label={t("scheduler.every_month_on")}
                onChange={e => setMonthDay(Math.max(1, Math.min(28, +e.target.value)))} className={num} />
              <span className="text-text-dim">{t("scheduler.day_suffix")}</span>
              {timeSelect}
            </div>
          )}
          {scheduleType === "custom" && (() => {
            const fields = customCron.split(/\s+/);
            while (fields.length < 5) fields.push("*");
            const updateField = (idx: number, v: string) => {
              const f = [...fields]; f[idx] = v;
              setCustomCron(f.slice(0, 5).join(" "));
            };
            return (
              <div className="grid grid-cols-5 gap-2 w-full">
                {cronFieldHeaders.map((h, i) => (
                  <div key={i}>
                    <p className="text-[9px] font-bold text-text-dim/50 text-center mb-1">{h}</p>
                    <select value={fields[i] || "*"} onChange={e => updateField(i, e.target.value)}
                      className="w-full h-9 rounded-lg border border-border-subtle bg-main text-xs font-mono text-center outline-none focus:border-brand transition-colors">
                      {withCurrent(CUSTOM_CRON_OPTS[i], fields[i] || "*").map(v => <option key={v} value={v}>{v}</option>)}
                    </select>
                  </div>
                ))}
              </div>
            );
          })()}
        </div>

        {/* Timezone picker */}
        <div className="mx-5 mt-1 mb-2 flex items-center gap-2">
          <label className="text-[10px] font-bold text-text-dim/50 uppercase shrink-0">{t("scheduler.timezone", { defaultValue: "Timezone" })}</label>
          <select value={timezone} onChange={e => setTimezone(e.target.value)}
            className="flex-1 h-8 rounded-lg border border-border-subtle bg-main px-2 text-xs outline-none focus:border-brand transition-colors">
            {timezoneOptions.map(tz => <option key={tz} value={tz}>{tz.replace(/_/g, " ")}</option>)}
          </select>
        </div>

        {/* Result bar */}
        <div className="mx-5 mt-1 mb-4 flex items-center justify-between rounded-xl bg-main px-4 py-2.5">
          <span className={`text-xs font-medium ${cronValid ? "text-text-dim" : "text-error"}`}>
            {describeCron(previewCron)}{timezone !== "UTC" ? ` (${timezone.split("/").pop()?.replace(/_/g, " ")})` : " (UTC)"}
          </span>
          <code className={`text-[11px] font-mono font-bold px-2 py-0.5 rounded-md ${
            cronValid ? "bg-brand/10 text-brand" : "bg-error/10 text-error"
          }`}>{previewCron}</code>
        </div>

        {/* Actions */}
        <div className="flex gap-2 px-5 pb-5">
          <Button variant="primary" className="flex-1" onClick={() => onSave(previewCron, timezone)} disabled={!cronValid}>{t("common.save")}</Button>
          <Button variant="secondary" className="flex-1" onClick={onClose}>{t("common.cancel")}</Button>
        </div>
    </Modal>
  );
}
