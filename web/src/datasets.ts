// Dataset selection: which datasets are shown, their kind sub-filters, colours, and how a
// selection turns into API filters. Pure, so it is unit-tested without a map.
import type { DatasetInfo, Filter } from './api/types';
import { CATEGORICAL, OTHER_COLOR, type RGBA } from './layers/palette';

/**
 * Preferred categorical slot for the NYC sources, so a dataset keeps its colour whatever
 * else is loaded or toggled. Names are chosen by each source, so this is only a hint: the
 * panel lists whatever /api/datasets returns. A slot goes to the first dataset (by id)
 * claiming it; everything else takes the free slots in id order, and past eight the
 * neutral "other" colour (categorical hues are never cycled).
 */
const SLOT_BY_NAME: Record<string, number> = {
  citibike: 0, // blue
  mta_bus: 1, // orange
  ais: 2, // aqua
  taxi: 3, // yellow, like the cabs drawn at street zoom
  nyc311: 4, // magenta
  sim: 5, // green
  aircraft: 6, // purple
  opensky: 6,
  collisions: 7, // red
};

export function datasetColors(datasets: readonly Pick<DatasetInfo, 'name' | 'id'>[]): Map<string, RGBA> {
  const byId = [...datasets].sort((a, b) => a.id - b.id);
  const slotOf = new Map<string, number>();
  const used = new Set<number>();
  for (const d of byId) {
    const slot = SLOT_BY_NAME[d.name];
    if (slot !== undefined && !used.has(slot)) {
      slotOf.set(d.name, slot);
      used.add(slot);
    }
  }
  const free = CATEGORICAL.map((_, i) => i).filter((i) => !used.has(i));
  const out = new Map<string, RGBA>();
  for (const d of byId) {
    const slot = slotOf.get(d.name) ?? free.shift();
    out.set(d.name, slot === undefined ? OTHER_COLOR : CATEGORICAL[slot]!);
  }
  return out;
}

// --- kind sub-filters ------------------------------------------------------------------

/**
 * Optional per-dataset sub-filters, for datasets with a few well-known kinds. `kinds` are
 * checkboxes (all checked = no filter); `flags` add a filter field when checked.
 */
export type SubFilterDef = {
  kinds?: { value: string; label: string }[];
  flags?: { id: string; label: string; filter: Pick<Filter, 'min_attr1'> }[];
};

export const SUB_FILTERS: Record<string, SubFilterDef> = {
  citibike: { flags: [{ id: 'has_bikes', label: 'Has bikes', filter: { min_attr1: 1 } }] },
  collisions: {
    kinds: [
      { value: 'fatal', label: 'Fatal' },
      { value: 'injury', label: 'Injury' },
      { value: 'property', label: 'Property only' },
    ],
  },
};
// `kind` is the ADS-B emitter category (most aircraft report none: `unknown`).
SUB_FILTERS.opensky = SUB_FILTERS.aircraft = {
  kinds: [
    { value: 'large', label: 'Large' },
    { value: 'heavy', label: 'Heavy' },
    { value: 'high_vortex', label: 'High vortex (B757)' },
    { value: 'small', label: 'Small' },
    { value: 'light', label: 'Light' },
    { value: 'rotorcraft', label: 'Rotorcraft' },
    { value: 'high_performance', label: 'High performance' },
    { value: 'glider', label: 'Glider' },
    { value: 'lighter_than_air', label: 'Lighter than air' },
    { value: 'uav', label: 'UAV' },
    { value: 'ground_vehicle', label: 'Ground vehicle' },
    { value: 'unknown', label: 'Unknown' },
  ],
};

export type SubFilterState = { hiddenKinds: Set<string>; flags: Set<string> };

export type DatasetSelection = {
  /** Every dataset seen so far, on or off. New datasets start on. */
  enabled: Map<string, boolean>;
  sub: Map<string, SubFilterState>;
};

export function emptySelection(): DatasetSelection {
  return { enabled: new Map(), sub: new Map() };
}

/** Register datasets from /api/datasets; existing choices are kept. Returns true if any were new. */
export function syncSelection(sel: DatasetSelection, datasets: readonly DatasetInfo[]): boolean {
  let added = false;
  for (const d of datasets) {
    if (!sel.enabled.has(d.name)) {
      sel.enabled.set(d.name, true);
      added = true;
    }
  }
  return added;
}

function subState(sel: DatasetSelection, name: string): SubFilterState {
  let s = sel.sub.get(name);
  if (!s) sel.sub.set(name, (s = { hiddenKinds: new Set(), flags: new Set() }));
  return s;
}

export function setKindShown(sel: DatasetSelection, name: string, kind: string, shown: boolean): void {
  const s = subState(sel, name);
  if (shown) s.hiddenKinds.delete(kind);
  else s.hiddenKinds.add(kind);
}

export function setFlag(sel: DatasetSelection, name: string, flag: string, on: boolean): void {
  const s = subState(sel, name);
  if (on) s.flags.add(flag);
  else s.flags.delete(flag);
}

/** The extra filter for one dataset's sub-filter, or null when it shows every row. */
export function subFilterFor(sel: DatasetSelection, name: string): Omit<Filter, 'datasets'> | null {
  const def = SUB_FILTERS[name];
  const s = sel.sub.get(name);
  if (!def || !s) return null;
  const f: Omit<Filter, 'datasets'> = {};
  if (def.kinds && s.hiddenKinds.size) f.kinds = def.kinds.map((k) => k.value).filter((k) => !s.hiddenKinds.has(k));
  for (const flag of def.flags ?? []) if (s.flags.has(flag.id)) Object.assign(f, flag.filter);
  return Object.keys(f).length ? f : null;
}

// --- selection → API filters -------------------------------------------------------------

/**
 * One slice of the selection that refreshes on its own schedule: live datasets reload on the
 * 2 s clock, static ones only when /api/datasets reports a change.
 *
 * `datasets` feeds /api/aggregate (which only filters by dataset). `groups` are the row
 * filters for /api/points, /api/zone-counts and /api/knn: the API applies `kinds` and
 * `min_attr1` to every dataset in a request, so each dataset with an active sub-filter
 * gets its own group and the results are combined client-side.
 */
export type QueryPart = { live: boolean; datasets?: string[]; groups: Filter[] };

/**
 * Parts for the current selection; empty when nothing is shown. Before /api/datasets has
 * loaded (`datasets` null) it is one unfiltered live part, so the map still shows data.
 */
export function queryParts(datasets: readonly DatasetInfo[] | null, sel: DatasetSelection): QueryPart[] {
  if (!datasets) return [{ live: true, groups: [{}] }];
  const parts: QueryPart[] = [];
  for (const live of [true, false]) {
    const names = datasets.filter((d) => d.live === live && sel.enabled.get(d.name) !== false).map((d) => d.name);
    if (!names.length) continue;
    const plain = names.filter((n) => !subFilterFor(sel, n));
    const groups: Filter[] = plain.length ? [{ datasets: plain }] : [];
    for (const n of names) {
      const f = subFilterFor(sel, n);
      if (f) groups.push({ datasets: [n], ...f });
    }
    parts.push({ live, datasets: names, groups });
  }
  return parts;
}

/** Every row filter across parts (for one-shot queries such as zone counts and kNN). */
export function allGroups(parts: readonly QueryPart[]): Filter[] {
  return parts.flatMap((p) => p.groups);
}

/** A single filter covering the selection, ignoring sub-filters when there are several groups (plan view). */
export function planFilter(parts: readonly QueryPart[]): Filter | null {
  const groups = allGroups(parts);
  if (groups.length === 0) return null;
  if (groups.length === 1) return groups[0]!;
  return { datasets: parts.flatMap((p) => p.datasets ?? []) };
}

/**
 * Changes whenever a static dataset may have gained or lost rows. It covers hidden datasets
 * too, so re-enabling one never serves tiles cached before it changed.
 */
export function staticSignature(datasets: readonly DatasetInfo[] | null): string {
  if (!datasets) return '';
  return datasets
    .filter((d) => !d.live)
    .map((d) => `${d.name}:${d.count}:${d.last_update ?? ''}`)
    .join('|');
}

// --- display helpers -------------------------------------------------------------------

/** "just now", "12 s ago", "5 min ago", "3 h ago", "4 d ago", "5 mo ago", "11 y ago" (or "in …"). */
export function relativeTime(epochS: number, nowMs = Date.now()): string {
  const d = Math.round(nowMs / 1000 - epochS);
  const a = Math.abs(d);
  const fmt = (n: number, u: string) => (d >= 0 ? `${n} ${u} ago` : `in ${n} ${u}`);
  if (a < 5) return 'just now';
  if (a < 90) return fmt(a, 's');
  if (a < 90 * 60) return fmt(Math.round(a / 60), 'min');
  if (a < 36 * 3600) return fmt(Math.round(a / 3600), 'h');
  if (a < 60 * 86400) return fmt(Math.round(a / 86400), 'd');
  if (a < 730 * 86400) return fmt(Math.round(a / (30.44 * 86400)), 'mo');
  return fmt(Math.round(a / (365.25 * 86400)), 'y');
}

export function datasetTitle(d: Pick<DatasetInfo, 'name' | 'label'>): string {
  return d.label || d.name;
}

/** Colours keyed by the `dataset` column value (dataset id). */
export function colorsById(datasets: readonly Pick<DatasetInfo, 'name' | 'id'>[]): Map<number, RGBA> {
  const byName = datasetColors(datasets);
  return new Map(datasets.map((d) => [d.id, byName.get(d.name)!]));
}

export type DatasetRow = {
  name: string;
  title: string;
  color: RGBA;
  live: boolean;
  enabled: boolean;
  count: string;
  updated: string;
  kinds: { value: string; label: string; checked: boolean }[];
  flags: { id: string; label: string; checked: boolean }[];
};

/** What the dataset panel shows, one row per dataset in /api/datasets order. */
export function datasetRows(datasets: readonly DatasetInfo[], sel: DatasetSelection, nowMs = Date.now()): DatasetRow[] {
  const colors = datasetColors(datasets);
  return datasets.map((d) => {
    const def = SUB_FILTERS[d.name] ?? {};
    const sub = sel.sub.get(d.name);
    return {
      name: d.name,
      title: datasetTitle(d),
      color: colors.get(d.name)!,
      live: d.live,
      enabled: sel.enabled.get(d.name) !== false,
      count: `${d.count.toLocaleString('en-US')} ${d.count === 1 ? 'row' : 'rows'}`,
      updated: d.last_update === null ? 'no data' : `updated ${relativeTime(d.last_update, nowMs)}`,
      kinds: (def.kinds ?? []).map((k) => ({ ...k, checked: !sub?.hiddenKinds.has(k.value) })),
      flags: (def.flags ?? []).map((f) => ({ id: f.id, label: f.label, checked: !!sub?.flags.has(f.id) })),
    };
  });
}
