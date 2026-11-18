// Which picture each object gets (pure, unit-tested): dataset + kind/route/attrs → icon
// variant, and how big it is drawn (true scale in metres, with a per-variant pixel minimum).
// The drawings themselves are in ./shapes.ts; docs/vehicle-icons.md has the sources.

/** Map-scale icons: drawn flat on the map at true size, rotated by heading. */
export type VehicleVariant =
  | 'bus_local'
  | 'bus_artic_sbs'
  | 'bus_artic_local'
  | 'bus_sbs'
  | 'bus_coach'
  | 'taxi'
  | 'ship_container'
  | 'ship_tanker'
  | 'ship_tug'
  | 'ship_si_ferry'
  | 'ship_ferry'
  | 'ship_pleasure'
  | 'ship_other'
  | 'air_narrow'
  | 'air_wide'
  | 'air_regional'
  | 'air_turboprop'
  | 'air_light'
  | 'air_heli'
  | 'air_ground'
  | 'car';

/** Screen-size markers (not rotated): Citi Bike stations, with the bikes share in eighths. */
export type MarkerVariant = `station_${0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8}` | 'station_offline' | 'ebike';

export type Variant = VehicleVariant | MarkerVariant;

export type VehicleSpec = {
  /** Real length (bow/nose to stern/tail) and width (beam / wingspan / rotor), metres. */
  length: number;
  width: number;
  /** Smallest drawn length in pixels, so the vehicle stays visible when zoomed out. */
  minPx: number;
  /** Draw order: higher is drawn on top (ships under road traffic under aircraft). */
  layer: number;
};

// Dimensions: see docs/vehicle-icons.md for the source of each number.
export const VEHICLES: Record<VehicleVariant, VehicleSpec> = {
  bus_local: { length: 12.5, width: 2.6, minPx: 13, layer: 2 }, // New Flyer XD40 / Nova LFS, 40 ft
  bus_sbs: { length: 12.5, width: 2.6, minPx: 13, layer: 2 },
  bus_artic_sbs: { length: 18.3, width: 2.6, minPx: 17, layer: 2 }, // New Flyer XD60 / Nova LFS Artic, 60 ft
  bus_artic_local: { length: 18.3, width: 2.6, minPx: 17, layer: 2 },
  bus_coach: { length: 13.7, width: 2.6, minPx: 14, layer: 2 }, // MCI D4500CT / Prevost X3-45, 45 ft
  taxi: { length: 5.4, width: 2.0, minPx: 8, layer: 1 }, // Ford Crown Victoria (P71/P7B), 212 in
  car: { length: 4.6, width: 1.85, minPx: 7, layer: 1 },
  ship_container: { length: 300, width: 48, minPx: 30, layer: 0 },
  ship_tanker: { length: 183, width: 32, minPx: 26, layer: 0 },
  ship_tug: { length: 30, width: 11, minPx: 12, layer: 0 },
  ship_si_ferry: { length: 97.5, width: 21.3, minPx: 22, layer: 0 }, // Ollis class, 320 × 70 ft
  ship_ferry: { length: 26, width: 8.5, minPx: 13, layer: 0 }, // NYC Ferry 85 ft catamaran
  ship_pleasure: { length: 12, width: 4, minPx: 9, layer: 0 },
  ship_other: { length: 20, width: 6, minPx: 10, layer: 0 },
  air_narrow: { length: 37.6, width: 35.8, minPx: 22, layer: 3 }, // A320
  air_wide: { length: 62.8, width: 60.1, minPx: 28, layer: 3 }, // 787-9
  air_regional: { length: 31.7, width: 26.0, minPx: 19, layer: 3 }, // E175
  air_turboprop: { length: 32.8, width: 28.4, minPx: 19, layer: 3 }, // Dash 8 Q400
  air_light: { length: 8.3, width: 11.0, minPx: 13, layer: 3 }, // Cessna 172
  air_heli: { length: 12.7, width: 10.7, minPx: 15, layer: 3 }, // Bell 407 (rotor 10.7 m)
  air_ground: { length: 6, width: 2.4, minPx: 8, layer: 1 }, // airport surface vehicle
};

/** Marker sizes, pixels. */
export const MARKER_PX: Record<'station' | 'ebike', number> = { station: 18, ebike: 18 };

// --- metres → pixels ----------------------------------------------------------------------

const EARTH_CIRCUMFERENCE_M = 40_075_016.686;

/** Ground metres per CSS pixel at a MapLibre zoom (512 px world at z0) and latitude. */
export function metersPerPixel(zoom: number, lat: number): number {
  return (EARTH_CIRCUMFERENCE_M * Math.cos((lat * Math.PI) / 180)) / (512 * 2 ** zoom);
}

/**
 * On-screen length in pixels of a map-scale icon: its true length at this zoom, but never
 * below the variant's minimum (the same clamp the icon layer's shader applies).
 */
export function vehiclePixelLength(v: VehicleVariant, zoom: number, lat: number): number {
  const spec = VEHICLES[v];
  return Math.max(spec.minPx, spec.length / metersPerPixel(zoom, lat));
}

/** Lowest zoom at which the variant is drawn at true scale (its minimum no longer applies). */
export function trueScaleZoom(v: VehicleVariant, lat: number): number {
  const spec = VEHICLES[v];
  return Math.log2((EARTH_CIRCUMFERENCE_M * Math.cos((lat * Math.PI) / 180)) / (512 * (spec.length / spec.minPx)));
}

// --- data → variant -----------------------------------------------------------------------

/** MTA routes regularly run with 60 ft articulated buses (besides SBS); see the docs. */
const ARTIC_LOCAL_ROUTES = new Set(['M15', 'M101', 'M102', 'M103', 'Bx12', 'Bx41', 'B44', 'B46', 'Q44', 'Q58']);
/** SBS routes run with 40 ft buses (the rest of SBS uses artics). */
const SBS_40FT_ROUTES = new Set(['S79+', 'Q52+', 'Q53+', 'B82+']);

/** mta_bus: kind = local/sbs/express/shuttle/bus, route = route id (M15, M14D+, BXM7). */
export function busVariant(kind: string, route: string): VehicleVariant {
  const r = route.trim();
  if (kind === 'express' || /^(X|BM|BXM|QM|SIM)\d/i.test(r)) return 'bus_coach';
  if (kind === 'sbs' || r.endsWith('+')) return SBS_40FT_ROUTES.has(r) ? 'bus_sbs' : 'bus_artic_sbs';
  // Route ids are case-sensitive in GTFS (Bx12), but be lenient.
  const norm = r.replace(/^BX/i, 'Bx');
  if (ARTIC_LOCAL_ROUTES.has(norm)) return 'bus_artic_local';
  return 'bus_local';
}

/** Staten Island Ferry boats (NYC DOT), as AIS vessel names. */
const SI_FERRIES = [
  'MICHAEL H OLLIS',
  'SSG MICHAEL H OLLIS',
  'SANDY GROUND',
  'DOROTHY DAY',
  'GUY V MOLINARI',
  'SEN JOHN J MARCHI',
  'SENATOR JOHN J MARCHI',
  'SPIRIT OF AMERICA',
  'ANDREW J BARBERI',
  'SAMUEL I NEWHOUSE',
  'JOHN F KENNEDY',
];
const norm = (s: string) => s.toUpperCase().replace(/[^A-Z0-9 ]/g, '').replace(/\s+/g, ' ').trim();

/** ais: kind = cargo/tanker/passenger/tug/pleasure/other or "", route = vessel name. */
export function shipVariant(kind: string, name: string): VehicleVariant {
  const n = norm(name);
  if (n && (n.includes('STATEN ISLAND') || SI_FERRIES.some((s) => n === s || n.endsWith(` ${s}`)))) return 'ship_si_ferry';
  switch (kind) {
    case 'cargo':
      return 'ship_container';
    case 'tanker':
      return 'ship_tanker';
    case 'tug':
      return 'ship_tug';
    case 'passenger':
      return 'ship_ferry';
    case 'pleasure':
      return 'ship_pleasure';
    default:
      return 'ship_other';
  }
}

/**
 * ADS-B emitter category → silhouette. Accepts the OpenSky state-vector `category` number
 * (0–20) or the DO-260 letter code (A1–A7, B1–B7, C1–C3) and a few words.
 */
export function aircraftCategoryVariant(category: string): VehicleVariant | null {
  const c = category.trim().toUpperCase();
  const byNum: Record<string, VehicleVariant> = {
    '2': 'air_light', // light < 15 500 lbs
    '3': 'air_regional', // small 15 500–75 000 lbs
    '4': 'air_narrow', // large 75 000–300 000 lbs
    '5': 'air_narrow', // high vortex large (757)
    '6': 'air_wide', // heavy > 300 000 lbs
    '7': 'air_narrow', // high performance
    '8': 'air_heli', // rotorcraft
    '9': 'air_light', // glider
    '12': 'air_light', // ultralight
    '14': 'air_light', // UAV
    '16': 'air_ground', // surface emergency vehicle
    '17': 'air_ground', // surface service vehicle
  };
  const byCode: Record<string, string> = { A1: '2', A2: '3', A3: '4', A4: '5', A5: '6', A6: '7', A7: '8', B1: '9', B4: '12', B6: '14', C1: '16', C2: '17' };
  // Category names as the aircraft feeder writes them into `kind` (and a few synonyms).
  const byWord: Record<string, VehicleVariant> = {
    LIGHT: 'air_light',
    SMALL: 'air_regional',
    REGIONAL: 'air_regional',
    LARGE: 'air_narrow',
    HIGH_VORTEX: 'air_narrow',
    HIGH_PERFORMANCE: 'air_narrow',
    HEAVY: 'air_wide',
    ROTORCRAFT: 'air_heli',
    HELICOPTER: 'air_heli',
    TURBOPROP: 'air_turboprop',
    GLIDER: 'air_light',
    LIGHTER_THAN_AIR: 'air_light',
    UAV: 'air_light',
    GROUND_VEHICLE: 'air_ground',
  };
  return byNum[c] ?? byNum[byCode[c] ?? ''] ?? byWord[c] ?? null;
}

/** Regional operators (ICAO prefix) flying E175/CRJ at LGA/JFK/EWR, and turboprop operators. */
const REGIONAL_AIRLINES = new Set(['RPA', 'EDV', 'ENY', 'SKW', 'ASH', 'PDT', 'JIA', 'GJS', 'CPZ', 'QXE']);
const TURBOPROP_AIRLINES = new Set(['CJC', 'PCO', 'HKA']);
/** Long-haul-only carriers seen at JFK: their flights there are widebodies. */
const WIDEBODY_AIRLINES = new Set(['BAW', 'VIR', 'AFR', 'DLH', 'KLM', 'SWR', 'UAE', 'QTR', 'ETD', 'SIA', 'CPA', 'KAL', 'AAR', 'JAL', 'ANA', 'CCA', 'ELY', 'THY', 'AIC', 'SAA', 'ETH', 'EIN', 'IBE', 'ITY', 'TAP', 'LAN', 'AVA', 'SVA', 'PAL', 'KQA']);

/** ICAO airline designator of an airline callsign ("JBU1234" → "JBU"); null for registrations (N123AB). */
export function airlineOf(callsign: string): string | null {
  const m = /^([A-Z]{3})\d/.exec(callsign.trim().toUpperCase());
  return m ? m[1]! : null;
}

/** Below this airborne speed (≈ 50 kt) a fixed-wing aircraft cannot fly: it is a helicopter. */
export const HOVER_MAX_MS = 26;

/**
 * aircraft, two schemas: kind = airborne / on_ground (attr2 = vertical rate), or kind = the
 * emitter category name (`heavy`, `rotorcraft`, `unknown`, …) with attr2 = on_ground 1 / 0.
 * Route = callsign. Silhouette from the category when there is one, else a guess: anything
 * airborne slower than ~50 kt is a helicopter; registrations (N-numbers) are general
 * aviation, regional and long-haul operators get their typical type, other airlines a
 * narrowbody. `attr2` is only read as the on-ground flag in the category schema.
 */
export function aircraftVariant(kind: string, callsign: string, speed = 0, attr2 = 0): VehicleVariant {
  for (const part of kind.split(/[:/|,]/)) {
    const v = aircraftCategoryVariant(part);
    if (v) return v;
  }
  // Altitude is no airborne signal: barometric altitude reads negative on final at JFK.
  const legacy = kind === 'airborne' || kind === 'on_ground';
  const airborne = legacy ? kind === 'airborne' : attr2 === 0;
  if (airborne && speed > 0 && speed < HOVER_MAX_MS) return 'air_heli';
  const cs = callsign.trim().toUpperCase();
  const airline = airlineOf(cs);
  if (!airline) return cs ? 'air_light' : 'air_narrow';
  if (REGIONAL_AIRLINES.has(airline)) return 'air_regional';
  if (TURBOPROP_AIRLINES.has(airline)) return 'air_turboprop';
  if (WIDEBODY_AIRLINES.has(airline)) return 'air_wide';
  return 'air_narrow';
}

/** Highest altitude drawn, metres (airliners cruise at ~12 km; anything above is bad data). */
export const MAX_ALTITUDE_M = 20_000;

/**
 * Height above the ground to draw an aircraft at, metres. The aircraft feed writes the
 * barometric (else geometric) altitude to `attr1` (0 when it has none) and, in the category
 * schema, the on-ground flag to `attr2`. Missing, zero, negative (barometric altitude reads
 * below zero on final at JFK), non-finite or on-ground → 0, drawn on the ground; other datasets
 * have no altitude.
 */
export function altitudeM(dataset: string, kind: string, attr1: number, attr2: number): number {
  if (dataset !== 'aircraft' && dataset !== 'opensky') return 0;
  if (kind === 'on_ground' || (kind !== 'airborne' && attr2 === 1)) return 0;
  return Number.isFinite(attr1) && attr1 > 0 ? Math.min(attr1, MAX_ALTITUDE_M) : 0;
}

/** citibike: kind = station_has_bikes/empty/full/offline or ebike; attr1 bikes, attr2 docks. */
export function citibikeVariant(kind: string, bikes: number, docks: number): MarkerVariant {
  if (kind === 'ebike') return 'ebike';
  if (kind === 'station_offline' || kind === 'station_closed') return 'station_offline';
  if (kind === 'station_empty') return 'station_0';
  if (kind === 'station_full') return 'station_8';
  const total = bikes + docks;
  if (!(total > 0)) return bikes > 0 ? 'station_8' : 'station_0';
  let eighths = Math.round((8 * bikes) / total);
  // Keep "some bikes" and "some docks" distinguishable from empty and full.
  if (bikes > 0 && eighths === 0) eighths = 1;
  if (docks > 0 && eighths === 8) eighths = 7;
  return `station_${eighths}` as MarkerVariant;
}

/**
 * The variant for one object, or null to keep a plain dot (datasets without a picture,
 * e.g. 311 requests and collisions).
 */
export function variantFor(dataset: string, kind: string, route: string, attr1: number, attr2: number, speed = 0): Variant | null {
  switch (dataset) {
    case 'mta_bus':
      return busVariant(kind, route);
    case 'ais':
      return shipVariant(kind, route);
    case 'aircraft':
    case 'opensky':
      return aircraftVariant(kind, route, speed, attr2);
    case 'citibike':
      return citibikeVariant(kind, attr1, attr2);
    case 'taxi':
      return 'taxi';
    case 'sim':
      return 'car';
    default:
      return null;
  }
}

export function isVehicle(v: Variant): v is VehicleVariant {
  return v in VEHICLES;
}

/** Manhattan's street grid is rotated ~29° east of true north (avenues run 29° / 209°). */
export const MANHATTAN_GRID_DEG = 29;

/**
 * Heading to draw a vehicle at, degrees clockwise from north. Taxi pickups carry no heading
 * (the loader sends 0), so heading-less cabs are parked along the avenues instead of all
 * pointing due north across the street grid. Markers never rotate.
 */
export function drawnHeading(v: Variant, heading: number, speed: number): number {
  if (!isVehicle(v)) return 0;
  if (v === 'taxi' && heading === 0 && speed === 0) return MANHATTAN_GRID_DEG;
  return heading;
}

/** The picture shown for a dataset in the panel legend. */
export const LEGEND_VARIANT: Record<string, Variant> = {
  mta_bus: 'bus_local',
  ais: 'ship_tug',
  aircraft: 'air_narrow',
  opensky: 'air_narrow',
  citibike: 'station_5',
  taxi: 'taxi',
  sim: 'car',
};

/** What each picture shows (tooltips, docs). */
export const VARIANT_LABELS: Record<Variant, string> = {
  bus_local: '40 ft bus, local livery',
  bus_sbs: '40 ft bus, Select Bus Service livery',
  bus_artic_sbs: '60 ft articulated bus, Select Bus Service livery',
  bus_artic_local: '60 ft articulated bus, local livery',
  bus_coach: '45 ft express coach',
  taxi: 'Yellow cab (Crown Victoria)',
  car: 'Car',
  ship_container: 'Container ship',
  ship_tanker: 'Tanker',
  ship_tug: 'Harbor tug',
  ship_si_ferry: 'Staten Island Ferry',
  ship_ferry: 'Passenger ferry (catamaran)',
  ship_pleasure: 'Motor yacht',
  ship_other: 'Workboat',
  air_narrow: 'Narrowbody twinjet (A320 / 737)',
  air_wide: 'Widebody twinjet (787 / 777 / A350)',
  air_regional: 'Regional jet (E175)',
  air_turboprop: 'Turboprop (Dash 8 Q400)',
  air_light: 'Light aircraft (Cessna 172)',
  air_heli: 'Helicopter',
  air_ground: 'Airport service vehicle',
  station_0: 'Citi Bike station, no bikes',
  station_1: 'Citi Bike station, 1/8 bikes',
  station_2: 'Citi Bike station, 2/8 bikes',
  station_3: 'Citi Bike station, 3/8 bikes',
  station_4: 'Citi Bike station, half bikes',
  station_5: 'Citi Bike station, 5/8 bikes',
  station_6: 'Citi Bike station, 6/8 bikes',
  station_7: 'Citi Bike station, 7/8 bikes',
  station_8: 'Citi Bike station, full (no free docks)',
  station_offline: 'Citi Bike station, offline',
  ebike: 'Dockless Citi Bike e-bike',
};

/** Every variant (atlas contents). */
export const ALL_VARIANTS = Object.keys(VARIANT_LABELS) as Variant[];
