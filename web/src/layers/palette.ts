export type RGBA = [number, number, number, number];

function hex(h: string, a = 255): RGBA {
  const n = parseInt(h.slice(1), 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255, a];
}

/** Sequential blue (light → dark) for density magnitude. */
export const BLUE_RAMP = ['#cde2fb', '#9ec5f4', '#6da7ec', '#3987e5', '#256abf', '#184f95', '#0d366b'].map((h) => hex(h));

/** Second sequential context (zones choropleth), orange light → dark. */
export const ORANGE_RAMP = ['#fde3d6', '#f9bea2', '#f3946b', '#eb6834', '#c94f1f', '#9a3a14'].map((h) => hex(h));

/** Categorical slots in fixed order (plan ranges). */
export const CATEGORICAL = ['#2a78d6', '#eb6834', '#1baf7a', '#eda100', '#e87ba4', '#008300', '#4a3aa7', '#e34948'].map((h) =>
  hex(h),
);

/** Datasets beyond the eight categorical slots (CATEGORICAL never cycles). */
export const OTHER_COLOR = hex('#898781');

export const POINT_COLOR = hex('#4a3aa7');
export const KNN_COLOR = hex('#e34948');

/** Linear interpolation along a ramp, t in [0, 1]. */
export function rampColor(ramp: RGBA[], t: number, alpha = 255): RGBA {
  const x = Math.max(0, Math.min(1, Number.isFinite(t) ? t : 0)) * (ramp.length - 1);
  const i = Math.min(ramp.length - 2, Math.floor(x));
  const f = x - i;
  const a = ramp[i]!;
  const b = ramp[i + 1]!;
  return [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f, alpha].map(Math.round) as RGBA;
}

/** Position of a count on a log scale whose top is `max`. */
export function logScale(count: number, max: number): number {
  if (max <= 1) return count > 0 ? 1 : 0;
  return Math.log1p(count) / Math.log1p(max);
}

export function cssColor([r, g, b]: RGBA): string {
  return `rgb(${r}, ${g}, ${b})`;
}

export function rampGradient(ramp: RGBA[]): string {
  return `linear-gradient(to right, ${ramp.map(cssColor).join(', ')})`;
}
