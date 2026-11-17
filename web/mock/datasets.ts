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
  attr: (rand: () => number, kind: string) => [number, number];
  /** Static datasets: updated_at is spread over this many seconds before `epoch` (default now). */
  ageS: number;
  epoch?: number;
};

const pick = <T>(xs: readonly T[], r: () => number): T => xs[Math.floor(r() * xs.length)]!;
const STREETS = ['Broadway', '5 Ave', 'Atlantic Ave', 'Queens Blvd', 'Grand Concourse', 'Flatbush Ave', 'W 42 St', 'Canal St', 'Northern Blvd', 'Hylan Blvd', 'Lexington Ave', 'Fulton St'];
const VESSELS = ['STATEN ISLAND FERRY', 'NY WATERWAY', 'MOIRA MCALLISTER', 'EVER GIVEN', 'CIRCLE LINE XII', 'SEASTREAK NEW YORK', 'MSC ANNA', 'ATLANTIC SALVOR'];
const AIRLINES = ['DAL', 'JBU', 'UAL', 'AAL', 'RPA', 'EDV', 'BAW', 'N'];
const BUS_ROUTES = ['M15', 'M86', 'B41', 'B46', 'Q58', 'Q44', 'Bx12', 'Bx19', 'S79', 'M14A', 'B63', 'Q10'];
const COMPLAINTS = ['Noise - Residential', 'Illegal Parking', 'HEAT/HOT WATER', 'Blocked Driveway', 'Street Condition', 'Noise - Street/Sidewalk', 'Water System', 'Dirty Condition'];

export const MOCK_DATASETS: MockDataset[] = [
  {
    id: 1,
    name: 'citibike',
    label: 'Citi Bike stations',
    ttl_s: 600,
    attrs: ['bikes available', 'docks available'],
    share: 0.04,
    place: 'hotspot',
    speed: [0, 0],
    turn: 0,
    kinds: [
      ['station', 0.96],
      ['station_closed', 0.04],
    ],
    route: (r, i) => `${pick(STREETS, r)} & ${(i % 120) + 1} St`,
    attr: (r, kind) => {
      if (kind === 'station_closed') return [0, 0];
      const bikes = r() < 0.2 ? 0 : Math.floor(r() * 30);
      return [bikes, Math.floor(r() * 25)];
    },
    ageS: 0,
  },
  {
    id: 2,
    name: 'mta_bus',
    label: 'MTA buses',
    ttl_s: 120,
    attrs: ['', ''],
    share: 0.05,
    place: 'land',
    speed: [2, 12],
    turn: 30,
    kinds: [['bus', 1]],
    route: (r) => pick(BUS_ROUTES, r),
    attr: () => [0, 0],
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
      ['underway', 0.6],
      ['anchored', 0.25],
      ['moored', 0.15],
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
    attrs: ['altitude (m)', 'vertical rate (m/s)'],
    share: 0.004,
    place: 'air',
    speed: [60, 230],
    turn: 4,
    kinds: [
      ['airborne', 0.9],
      ['on_ground', 0.1],
    ],
    route: (r) => `${pick(AIRLINES, r)}${100 + Math.floor(r() * 2800)}`,
    attr: (r, kind) => (kind === 'on_ground' ? [0, 0] : [300 + Math.round(r() * 10_000), Math.round((r() - 0.5) * 30)]),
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
    label: 'Yellow taxi pickups (Jan 2015)',
    ttl_s: null,
    attrs: ['fare ($)', 'passengers'],
    share: 0.246,
    place: 'hotspot',
    speed: [0, 0],
    turn: 0,
    kinds: [['pickup', 1]],
    route: (r) => (r() < 0.5 ? 'CMT' : 'VTS'),
    attr: (r) => [Math.round((3 + r() * 45) * 100) / 100, 1 + Math.floor(r() * 4)],
    ageS: 31 * 86400,
    epoch: Date.UTC(2015, 1, 1) / 1000,
  },
];

/** Weighted choice over [value, weight] pairs. */
export function pickWeighted(kinds: [string, number][], r: () => number): string {
  const total = kinds.reduce((a, [, w]) => a + w, 0);
  let x = r() * total;
  for (const [k, w] of kinds) if ((x -= w) <= 0) return k;
  return kinds[kinds.length - 1]![0];
}
