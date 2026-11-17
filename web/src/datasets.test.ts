import { describe, expect, it } from 'vitest';
import type { DatasetInfo, KnnBatch } from './api/types';
import {
  allGroups,
  colorsById,
  datasetColors,
  datasetRows,
  emptySelection,
  planFilter,
  queryParts,
  relativeTime,
  setFlag,
  setKindShown,
  staticSignature,
  subFilterFor,
  syncSelection,
} from './datasets';
import { objectTooltipRows } from './layers';
import { CATEGORICAL, OTHER_COLOR } from './layers/palette';
import { mergeNearest, zoneCountsFrom } from './state';

const ds = (id: number, name: string, live: boolean, extra: Partial<DatasetInfo> = {}): DatasetInfo => ({
  id,
  name,
  label: '',
  live,
  ttl_s: live ? 120 : null,
  count: 10,
  last_update: 1_700_000_000,
  attrs: ['', ''],
  ...extra,
});

const LIST = [ds(1, 'citibike', true), ds(2, 'mta_bus', true), ds(3, 'nyc311', false), ds(4, 'collisions', false)];

describe('dataset colours', () => {
  it('gives known datasets their fixed slot and unknown ones the free slots in id order', () => {
    const c = datasetColors([ds(9, 'zz', false), ds(1, 'citibike', true), ds(5, 'aa', false)]);
    expect(c.get('citibike')).toEqual(CATEGORICAL[0]);
    expect(c.get('aa')).toEqual(CATEGORICAL[1]); // id 5 before id 9
    expect(c.get('zz')).toEqual(CATEGORICAL[2]);
  });

  it('keeps colours stable when other datasets appear or are toggled', () => {
    const before = datasetColors(LIST);
    const after = datasetColors([...LIST, ds(8, 'aircraft', true), ds(9, 'new_feed', true)]);
    for (const d of LIST) expect(after.get(d.name)).toEqual(before.get(d.name));
  });

  it('gives a shared slot to the first claimant only, and never cycles past eight', () => {
    const c = datasetColors([ds(1, 'opensky', true), ds(2, 'aircraft', true)]);
    expect(c.get('opensky')).toEqual(CATEGORICAL[3]);
    expect(c.get('aircraft')).not.toEqual(CATEGORICAL[3]);
    const many = datasetColors(Array.from({ length: 10 }, (_, i) => ds(i + 1, `d${i}`, false)));
    expect([...many.values()].slice(0, 8)).toEqual(CATEGORICAL);
    expect(many.get('d8')).toEqual(OTHER_COLOR);
    expect(many.get('d9')).toEqual(OTHER_COLOR);
  });

  it('maps colours by the dataset column value', () => {
    const byId = colorsById(LIST);
    expect(byId.get(1)).toEqual(CATEGORICAL[0]);
    expect(byId.get(2)).toEqual(CATEGORICAL[1]);
  });
});

describe('dataset selection', () => {
  it('enables new datasets and keeps existing choices', () => {
    const sel = emptySelection();
    expect(syncSelection(sel, LIST)).toBe(true);
    sel.enabled.set('nyc311', false);
    expect(syncSelection(sel, [...LIST, ds(5, 'taxi', false)])).toBe(true);
    expect(sel.enabled.get('nyc311')).toBe(false);
    expect(sel.enabled.get('taxi')).toBe(true);
    expect(syncSelection(sel, LIST)).toBe(false);
  });

  it('builds sub-filters from kinds and flags', () => {
    const sel = emptySelection();
    expect(subFilterFor(sel, 'collisions')).toBeNull();
    setKindShown(sel, 'collisions', 'property', false);
    expect(subFilterFor(sel, 'collisions')).toEqual({ kinds: ['fatal', 'injury'] });
    setKindShown(sel, 'collisions', 'property', true);
    expect(subFilterFor(sel, 'collisions')).toBeNull();
    setFlag(sel, 'citibike', 'has_bikes', true);
    expect(subFilterFor(sel, 'citibike')).toEqual({ min_attr1: 1 });
    expect(subFilterFor(sel, 'nyc311')).toBeNull(); // no sub-filter defined
  });

  it('builds the panel rows from /api/datasets', () => {
    const sel = emptySelection();
    const list = [ds(1, 'citibike', true, { label: 'Citi Bike', count: 2013, last_update: 1000 }), ds(3, 'nyc311', false, { count: 1, last_update: null })];
    syncSelection(sel, list);
    sel.enabled.set('nyc311', false);
    setFlag(sel, 'citibike', 'has_bikes', true);
    const rows = datasetRows(list, sel, 1012_000);
    expect(rows.map((r) => [r.name, r.title, r.live, r.enabled, r.count, r.updated])).toEqual([
      ['citibike', 'Citi Bike', true, true, '2,013 rows', 'updated 12 s ago'],
      ['nyc311', 'nyc311', false, false, '1 row', 'no data'],
    ]);
    expect(rows[0]!.flags).toEqual([{ id: 'has_bikes', label: 'Has bikes', checked: true }]);
    expect(rows[0]!.color).toEqual(CATEGORICAL[0]);
    expect(rows[1]!.kinds).toEqual([]);
  });
});

describe('query parts (filter wiring)', () => {
  it('queries everything unfiltered before /api/datasets loads', () => {
    expect(queryParts(null, emptySelection())).toEqual([{ live: true, groups: [{}] }]);
  });

  it('splits live and static datasets and drops disabled ones', () => {
    const sel = emptySelection();
    syncSelection(sel, LIST);
    sel.enabled.set('mta_bus', false);
    expect(queryParts(LIST, sel)).toEqual([
      { live: true, datasets: ['citibike'], groups: [{ datasets: ['citibike'] }] },
      { live: false, datasets: ['nyc311', 'collisions'], groups: [{ datasets: ['nyc311', 'collisions'] }] },
    ]);
  });

  it('gives each sub-filtered dataset its own group, since API filters apply to every dataset in a request', () => {
    const sel = emptySelection();
    syncSelection(sel, LIST);
    setKindShown(sel, 'collisions', 'property', false);
    setFlag(sel, 'citibike', 'has_bikes', true);
    const parts = queryParts(LIST, sel);
    expect(parts).toEqual([
      { live: true, datasets: ['citibike', 'mta_bus'], groups: [{ datasets: ['mta_bus'] }, { datasets: ['citibike'], min_attr1: 1 }] },
      { live: false, datasets: ['nyc311', 'collisions'], groups: [{ datasets: ['nyc311'] }, { datasets: ['collisions'], kinds: ['fatal', 'injury'] }] },
    ]);
    expect(allGroups(parts)).toHaveLength(4);
    // The plan view takes a single filter: datasets only when sub-filters split the query.
    expect(planFilter(parts)).toEqual({ datasets: ['citibike', 'mta_bus', 'nyc311', 'collisions'] });
  });

  it('returns no parts when nothing is shown', () => {
    const sel = emptySelection();
    syncSelection(sel, LIST);
    for (const d of LIST) sel.enabled.set(d.name, false);
    expect(queryParts(LIST, sel)).toEqual([]);
    expect(planFilter([])).toBeNull();
  });

  it('uses a single group as the plan filter', () => {
    const sel = emptySelection();
    syncSelection(sel, LIST);
    expect(planFilter(queryParts([LIST[0]!], sel))).toEqual({ datasets: ['citibike'] });
  });

  it('changes the static signature only when static datasets change', () => {
    const a = staticSignature(LIST);
    expect(staticSignature(LIST.map((d) => (d.live ? { ...d, count: 999 } : d)))).toBe(a);
    expect(staticSignature(LIST.map((d) => (d.name === 'nyc311' ? { ...d, count: 11 } : d)))).not.toBe(a);
    expect(staticSignature(null)).toBe('');
  });
});

describe('combining per-group results', () => {
  const knn = (dist: number[], dataset: number): KnnBatch => ({
    length: dist.length,
    id: Uint32Array.from(dist, (_, i) => dataset * 100 + i),
    lng: new Float64Array(dist.length),
    lat: new Float64Array(dist.length),
    distance_m: Float64Array.from(dist),
    dataset: new Uint16Array(dist.length).fill(dataset),
    kind: dist.map(() => `k${dataset}`),
    route: dist.map(() => ''),
    updated_at: new Uint32Array(dist.length),
    attr1: new Float32Array(dist.length),
    attr2: new Float32Array(dist.length),
  });

  it('merges kNN results by distance and keeps k', () => {
    const m = mergeNearest([knn([1, 5, 9], 1), knn([2, 3], 2)], 4);
    expect(Array.from(m.distance_m)).toEqual([1, 2, 3, 5]);
    expect(Array.from(m.dataset)).toEqual([1, 2, 2, 1]);
    expect(m.kind).toEqual(['k1', 'k2', 'k2', 'k1']);
    expect(mergeNearest([], 3).length).toBe(0);
  });

  it('sums zone counts across groups', () => {
    const z = zoneCountsFrom(
      [
        { length: 2, zone_id: Uint32Array.of(1, 2), count: Uint32Array.of(3, 4) },
        { length: 1, zone_id: Uint32Array.of(2), count: Uint32Array.of(5) },
      ],
      null,
    );
    expect([...z.byZone]).toEqual([
      [1, 3],
      [2, 9],
    ]);
    expect(z.max).toBe(9);
  });
});

describe('tooltip and relative time', () => {
  it('formats relative times', () => {
    const now = 1_000_000_000;
    expect(relativeTime(1_000_000 - 2, now)).toBe('just now');
    expect(relativeTime(1_000_000 - 42, now)).toBe('42 s ago');
    expect(relativeTime(1_000_000 - 600, now)).toBe('10 min ago');
    expect(relativeTime(1_000_000 - 7200, now)).toBe('2 h ago');
    expect(relativeTime(1_000_000 - 3 * 86400, now)).toBe('3 d ago');
    expect(relativeTime(1_000_000 + 120, now)).toBe('in 2 min');
    expect(relativeTime(1_000_000 - 200 * 86400, now)).toBe('7 mo ago');
    expect(relativeTime(1_000_000 - 4307 * 86400, now)).toBe('12 y ago');
  });

  it('shows dataset, kind, route, updated_at and labelled attrs', () => {
    const list = [ds(1, 'citibike', true, { label: 'Citi Bike', attrs: ['bikes available', 'docks available'] })];
    const b = {
      dataset: Uint16Array.of(1),
      kind: ['station'],
      route: ['W 52 St & <11 Ave>'],
      updated_at: Uint32Array.of(1_000_000 - 30),
      attr1: Float32Array.of(7),
      attr2: Float32Array.of(12),
    };
    const html = objectTooltipRows(b, 0, list, 1_000_000_000);
    expect(html).toContain('Citi Bike');
    expect(html).toContain('station');
    expect(html).toContain('W 52 St &#38; &#60;11 Ave&#62;'); // escaped
    expect(html).toContain('30 s ago');
    expect(html).toContain('bikes available</span> 7');
    expect(html).toContain('docks available</span> 12');
    // Unknown dataset ids and unused attrs degrade gracefully.
    const other = objectTooltipRows({ ...b, dataset: Uint16Array.of(9) }, 0, list, 1_000_000_000);
    expect(other).toContain('#9');
    expect(other).not.toContain('bikes available');
  });
});
