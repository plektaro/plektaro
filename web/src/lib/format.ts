// SPDX-License-Identifier: AGPL-3.0-or-later
// How numbers, times and ids are shown.

const relative = new Intl.RelativeTimeFormat("en", { numeric: "auto" });
const steps: [Intl.RelativeTimeFormatUnit, number][] = [
  ["year", 31536000],
  ["month", 2592000],
  ["week", 604800],
  ["day", 86400],
  ["hour", 3600],
  ["minute", 60],
];

/** How long ago `seconds` (since 1970) was, such as "3 days ago". */
export function ago(seconds: number) {
  const difference = seconds - Date.now() / 1000;
  for (const [unit, length] of steps)
    if (Math.abs(difference) >= length) return relative.format(Math.round(difference / length), unit);
  return "just now";
}

/** The date and time, for a title. */
export function when(seconds: number) {
  return new Date(seconds * 1000).toLocaleString();
}

/** A size in bytes, such as "1.2 MB". */
export function size(bytes: number) {
  const units = ["B", "kB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1000 && unit < units.length - 1) {
    value /= 1000;
    unit += 1;
  }
  return `${unit === 0 ? value : value.toFixed(1)} ${units[unit]}`;
}

/** The beginning of an object id, enough to tell it apart. */
export function short(id: string) {
  return id.slice(0, 10);
}
