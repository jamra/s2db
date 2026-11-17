// Fake datasets for the mock backend, shaped like the built-in ones in CONTRACT.md (v2).

/** Where objects of a dataset spawn and may move. */
export type Placement = 'hotspot' | 'land' | 'water' | 'air';

export type MockDataset = {
  id: number;
  name: string;
  label: string;
  ttl_s: number | null;
  attrs: [string, string];
  /** Fraction of the mock's objects. */
  share: number;
  place: Placement;
  /** m/s range; [0, 0] = never moves. */
  speed: [number, number];
  /** Max heading change per tick, degrees. */
  turn: number;
  kinds: [string, number][]; // value, weight
  route: (rand: () => number, i: number) => string;
  /** Derive the kind from the route instead of `kinds` (MTA buses). */
  kindOf?: (route: string) => string;
  /** Moving objects start on one of these headings (e.g. along the street grid). */
  headings?: number[];
  attr: (rand: () => number, kind: string) => [number, number];
  /** Static datasets: updated_at is spread over this many seconds before `epoch` (default now). */
  ageS: number;
  epoch?: number;
};

const pick = <T>(xs: readonly T[], r: () => number): T => xs[Math.floor(r() * xs.length)]!;
const STREETS = ['Broadway', '5 Ave', 'Atlantic Ave', 'Queens Blvd', 'Grand Concourse', 'Flatbush Ave', 'W 42 St', 'Canal St', 'Northern Blvd', 'Hylan Blvd', 'Lexington Ave', 'Fulton St'];
const VESSELS = ['NY WATERWAY', 'MOIRA MCALLISTER', 'EVER GIVEN', 'CIRCLE LINE XII', 'SEASTREAK NEW YORK', 'MSC ANNA', 'ATLANTIC SALVOR', 'JRT MORAN', ''];
const AIRLINES = ['DAL', 'JBU', 'UAL', 'AAL', 'RPA', 'EDV', 'BAW', 'SWA', 'NKS', 'N'];
const BUS_ROUTES = ['M15', 'M15+', 'M86+', 'B41', 'B46+', 'Q58', 'Q44+', 'Bx12+', 'Bx19', 'S79+', 'M14D+', 'B63', 'Q10', 'BXM7', 'X27', 'QM2', 'SIM1C', 'M42', 'M4'];
/** Manhattan's street grid: avenues run ~29° east of true north, streets ~119°. */
export const GRID_HEADINGS = [29, 119, 209, 299];
const COMPLAINTS = ['Noise - Residential', 'Illegal Parking', 'HEAT/HOT WATER', 'Blocked Driveway', 'Street Condition', 'Noise - Street/Sidewalk', 'Water System', 'Dirty Condition'];

export const MOCK_DATASETS: MockDataset[] = [
  {
    id: 1,
    name: 'citibike',
    label: 'Citi Bike stations',
    ttl_s: 86_400,
    attrs: ['bikes available', 'docks available'],
    share: 0.04,
    place: 'hotspot',
    speed: [0, 0],
    turn: 0,
    kinds: [
      ['station_has_bikes', 0.75],
      ['station_empty', 0.08],
      ['station_full', 0.07],
      ['station_offline', 0.02],
      ['ebike', 0.08],
    ],
    route: (r, i) => `${pick(STREETS, r)} & ${(i % 120) + 1} St`,
    attr: (r, kind) => citibikeAttrs(r, kind),
    ageS: 0,
  },
  {
    id: 2,
    name: 'mta_bus',
    label: 'MTA buses',
    ttl_s: 180,
    attrs: ['bunched', ''],
    share: 0.05,
    place: 'land',
    speed: [2, 12],
    turn: 0,
    headings: GRID_HEADINGS,
    kinds: [['local', 1]],
    route: (r) => pick(BUS_ROUTES, r),
    kindOf: busKind,
    attr: (r) => [r() < 0.06 ? 1 : 0, 0],
    ageS: 0,
  },
  {
    id: 3,
    name: 'ais',
    label: 'AIS vessels',
    ttl_s: 900,
    attrs: ['', ''],
    share: 0.01,
    place: 'water',
    speed: [0, 8],
    turn: 10,
    kinds: [
      ['cargo', 0.08],
      ['tanker', 0.05],
      ['passenger', 0.22],
      ['tug', 0.3],
      ['pleasure', 0.22],
      ['other', 0.08],
      ['', 0.05],
    ],
    route: (r) => pick(VESSELS, r),
    attr: () => [0, 0],
    ageS: 0,
  },
  {
    id: 4,
    name: 'aircraft',
    label: 'Aircraft (OpenSky)',
    ttl_s: 120,
    attrs: ['altitude (m)', 'on ground (1/0)'],
    share: 0.004,
    place: 'air',
    speed: [60, 230],
    turn: 4,
    // ADS-B emitter category; most real aircraft send none ('unknown').
    kinds: [
      ['unknown', 0.6],
      ['large', 0.25],
      ['heavy', 0.06],
      ['small', 0.04],
      ['light', 0.03],
      ['rotorcraft', 0.02],
    ],
    route: (r) => `${pick(AIRLINES, r)}${100 + Math.floor(r() * 2800)}`,
    // attr2 = 1 for the ~10% parked at an airport (see World.spawn).
    attr: (r) => (r() < 0.1 ? [0, 1] : [300 + Math.round(r() * 10_000), 0]),
    ageS: 0,
  },
  {
    id: 5,
    name: 'nyc311',
    label: 'NYC 311 requests',
    ttl_s: null,
    attrs: ['', ''],
    share: 0.45,
    place: 'land',
    speed: [0, 0],
    turn: 0,
    kinds: COMPLAINTS.map((c, i) => [c, 1 / (i + 1)] as [string, number]),
    route: (r) => pick(['NYPD', 'HPD', 'DSNY', 'DOT', 'DEP'], r),
    attr: () => [0, 0],
    ageS: 365 * 86400,
  },
  {
    id: 6,
    name: 'collisions',
    label: 'Motor vehicle collisions',
    ttl_s: null,
    attrs: ['persons injured', 'persons killed'],
    share: 0.2,
    place: 'hotspot',
    speed: [0, 0],
    turn: 0,
    kinds: [
      ['fatal', 0.01],
      ['injury', 0.3],
      ['property', 0.69],
    ],
    route: (r) => pick(STREETS, r).toUpperCase(),
    attr: (r, kind) => (kind === 'fatal' ? [Math.floor(r() * 3), 1] : kind === 'injury' ? [1 + Math.floor(r() * 3), 0] : [0, 0]),
    ageS: 365 * 86400,
  },
  {
    id: 7,
    name: 'taxi',
    label: 'NYC yellow taxi pickups (2010)',
    ttl_s: null,
    attrs: ['trip distance (mi)', 'total amount (USD)'],
    share: 0.246,
    place: 'hotspot',
    speed: [0, 0],
    turn: 0,
    kinds: [
      ['cash', 0.6],
      ['credit', 0.38],
      ['no_charge', 0.01],
      ['dispute', 0.005],
      ['unknown', 0.005],
    ],
    route: (r) => pick(['CMT', 'VTS', 'DDS'], r),
    attr: (r) => {
      const mi = Math.round((0.4 + r() * 8) * 100) / 100;
      return [mi, Math.round((2.5 + mi * 2.1 + r() * 4) * 100) / 100];
    },
    ageS: 31 * 86400,
    epoch: Date.UTC(2010, 1, 1) / 1000,
  },
];

/** Same rule as the real feeder (crates/server/src/feeds/mta_bus.rs, PR #5). */
export function busKind(route: string): string {
  if (!route) return 'bus';
  if (route.endsWith('+')) return 'sbs';
  if (/^(X|BM|BXM|QM|SIM)\d/i.test(route)) return 'express';
  if (/^T\d/.test(route)) return 'shuttle';
  return 'local';
}

/** Citi Bike bikes / docks consistent with the station kind (the real feeder's rule). */
export function citibikeAttrs(r: () => number, kind: string): [number, number] {
  switch (kind) {
    case 'ebike':
      return [1, 0];
    case 'station_offline':
      return [0, 0];
    case 'station_empty':
      return [0, 5 + Math.floor(r() * 30)];
    case 'station_full':
      return [5 + Math.floor(r() * 30), 0];
    default:
      return [1 + Math.floor(r() * 30), 1 + Math.floor(r() * 25)];
  }
}

/** Citi Bike station kind for given counts. */
export function stationKind(bikes: number, docks: number): string {
  return bikes === 0 ? 'station_empty' : docks === 0 ? 'station_full' : 'station_has_bikes';
}

/** Weighted choice over [value, weight] pairs. */
export function pickWeighted(kinds: [string, number][], r: () => number): string {
  const total = kinds.reduce((a, [, w]) => a + w, 0);
  let x = r() * total;
  for (const [k, w] of kinds) if ((x -= w) <= 0) return k;
  return kinds[kinds.length - 1]![0];
}
