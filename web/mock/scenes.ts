// Hand-placed sample rows on top of the random mock world, so street-level views look like
// the real feeds: buses and cabs on Midtown avenues, the Staten Island Ferry and harbor
// traffic in the Upper Bay, aircraft at LaGuardia and JFK, a Citi Bike cluster around Union
// Square. Values follow CONTRACT.md's rows for each dataset (and PR #5 for mta_bus).

export type SceneObject = {
  dataset: string;
  lng: number;
  lat: number;
  heading: number;
  /** m/s; moving objects run straight along `heading` and restart after `loopM` metres. */
  speed: number;
  loopM?: number;
  kind: string;
  route: string;
  attr1?: number;
  attr2?: number;
};

const M_PER_DEG = 111_320;

/** Point `m` metres from (lng, lat) along a bearing (degrees clockwise from north). */
export function along(lng: number, lat: number, bearing: number, m: number): [number, number] {
  const r = (bearing * Math.PI) / 180;
  return [lng + (Math.sin(r) * m) / (M_PER_DEG * Math.cos((lat * Math.PI) / 180)), lat + (Math.cos(r) * m) / M_PER_DEG];
}

const AVE = 29; // Manhattan avenues, uptown
const ST = 119; // Manhattan streets, east

// 5th Ave & 34th St; other avenues are offsets along 34th St (metres east).
const FIFTH_34: [number, number] = [-73.98485, 40.74855];
const AVENUES: Record<string, number> = { '6th': -280, '5th': 0, Madison: 140, Park: 280, Lexington: 420, '3rd': 600 };
/** A point on an avenue `blocks` streets north of 34th St (≈ 80 m per block). */
function onAvenue(ave: keyof typeof AVENUES, blocks: number, side = 0): [number, number] {
  const [x, y] = along(FIFTH_34[0], FIFTH_34[1], ST, AVENUES[ave]! + side);
  return along(x, y, AVE, blocks * 80);
}
/** A point on a numbered street, `m` metres east of 5th Ave. */
function onStreet(street: number, m: number, side = 0): [number, number] {
  const [x, y] = along(FIFTH_34[0], FIFTH_34[1], AVE, (street - 34) * 80 + side);
  return along(x, y, ST, m);
}

function midtown(): SceneObject[] {
  const out: SceneObject[] = [];
  const bus = (p: [number, number], heading: number, route: string, kind: string, bunched = 0): SceneObject => ({
    dataset: 'mta_bus', lng: p[0], lat: p[1], heading, speed: 4, loopM: 700, kind, route, attr1: bunched,
  });
  // 5th Ave runs downtown (M1–M4, express coaches); Madison uptown.
  out.push(bus(onAvenue('5th', 9, 3), AVE + 180, 'M2', 'local', 1), bus(onAvenue('5th', 8.2, 3), AVE + 180, 'M2', 'local', 1));
  out.push(bus(onAvenue('5th', 4, 3), AVE + 180, 'M4', 'local'), bus(onAvenue('5th', 12, -3), AVE + 180, 'BXM7', 'express'));
  out.push(bus(onAvenue('5th', 1.5, -3), AVE + 180, 'X27', 'express'));
  out.push(bus(onAvenue('Madison', 2, 3), AVE, 'M1', 'local'), bus(onAvenue('Madison', 7, 3), AVE, 'M3', 'local'), bus(onAvenue('Madison', 11, -3), AVE, 'QM2', 'express'));
  // Crosstown: 34th St Select Bus Service (artics), 42nd St local.
  out.push(bus(onStreet(34, 80, 3), ST, 'M34+', 'sbs'), bus(onStreet(34, 330, -3), ST + 180, 'M34A+', 'sbs'), bus(onStreet(34, -200, 3), ST, 'M34+', 'sbs'));
  out.push(bus(onStreet(42, 200, 3), ST + 180, 'M42', 'local'), bus(onStreet(42, -120, -3), ST, 'M42', 'local'));
  // Lexington downtown / 3rd Ave uptown: M101/102/103 artics.
  out.push(bus(onAvenue('Lexington', 6, 3), AVE + 180, 'M101', 'local'), bus(onAvenue('3rd', 3, -3), AVE, 'M102', 'local'));
  out.push(bus(onAvenue('Park', 10, 0), AVE, 'Q32', 'local'));
  // Yellow cabs (static pickups; the real loader has no heading, so it is 0).
  const taxis: [number, number][] = [];
  for (const [ave, n] of [['5th', 14], ['Madison', 12], ['Park', 10], ['Lexington', 12], ['6th', 10], ['3rd', 8]] as const) {
    for (let k = 0; k < n; k++) taxis.push(onAvenue(ave, ((k * 37) % 140) / 10, ((k * 7) % 3) * 4 - 4));
  }
  for (const st of [34, 36, 38, 40, 42, 44]) for (let k = 0; k < 5; k++) taxis.push(onStreet(st, -260 + ((k * 173 + st * 31) % 860), k % 2 ? 3 : -3));
  taxis.forEach(([lng, lat], k) =>
    out.push({ dataset: 'taxi', lng, lat, heading: 0, speed: 0, kind: k % 3 ? 'cash' : 'credit', route: ['CMT', 'VTS', 'DDS'][k % 3]!, attr1: 1 + (k % 7) * 0.8, attr2: 6 + (k % 9) * 2.5 }),
  );
  return out;
}

function harbor(): SceneObject[] {
  const ship = (lng: number, lat: number, heading: number, speed: number, kind: string, route: string, loopM = 3000): SceneObject => ({ dataset: 'ais', lng, lat, heading, speed, loopM, kind, route });
  return [
    // Staten Island Ferry: Whitehall ↔ St George (~218° outbound).
    ship(-74.0255, 40.6905, 218, 8, 'passenger', 'SANDY GROUND', 4500),
    ship(-74.0505, 40.6705, 38, 8, 'passenger', 'SPIRIT OF AMERICA', 4500),
    ship(-74.0168, 40.6985, 160, 9, 'passenger', 'NYC FERRY SOUNDVIEW'),
    ship(-74.0432, 40.6608, 245, 3, 'cargo', 'MSC ANNA', 2500),
    ship(-74.0395, 40.6627, 245, 3, 'tug', 'MOIRA MCALLISTER', 2500),
    ship(-74.0638, 40.6295, 200, 0, 'tanker', 'ATLANTIC STAR'),
    ship(-74.0302, 40.6795, 10, 4, 'tug', 'JRT MORAN'),
    ship(-74.0352, 40.6862, 150, 6, 'pleasure', 'SEA BREEZE'),
    ship(-74.0215, 40.6732, 300, 2, '', ''),
  ];
}

function airports(): SceneObject[] {
  // kind = ADS-B emitter category (`unknown` when the transponder sends none, as most do); attr2 = 1 on the ground.
  const ac = (lng: number, lat: number, heading: number, speed: number, state: 'airborne' | 'on_ground', kind: string, route: string, alt = 0, loopM = 4000): SceneObject => ({
    dataset: 'aircraft', lng, lat, heading, speed, loopM, kind, route, attr1: alt, attr2: state === 'on_ground' ? 1 : 0,
  });
  return [
    // LaGuardia: arrivals on runway 22, departures off 13, a regional jet taxiing, gates.
    ac(-73.8583, 40.7905, 224, 70, 'airborne', 'large', 'JBU1234', 250),
    ac(-73.8752, 40.7792, 134, 0, 'on_ground', 'large', 'DAL2187'),
    ac(-73.8722, 40.7752, 314, 8, 'on_ground', 'small', 'RPA4521', 0, 600),
    ac(-73.8705, 40.7735, 45, 0, 'on_ground', 'large', 'AAL1180'),
    ac(-73.8775, 40.7710, 225, 0, 'on_ground', 'unknown', 'UAL611'),
    ac(-73.8648, 40.7718, 180, 0, 'on_ground', 'unknown', 'SWA2318'),
    ac(-73.8820, 40.7745, 0, 0, 'on_ground', 'light', 'N172SP'),
    // JFK: a heavy on final for 31R, gates at Terminals 7/8, a Spirit A320.
    ac(-73.7605, 40.6255, 314, 75, 'airborne', 'heavy', 'BAW117', 300),
    ac(-73.7895, 40.6465, 90, 0, 'on_ground', 'heavy', 'BAW178'),
    ac(-73.7860, 40.6475, 270, 0, 'on_ground', 'heavy', 'AAL100'),
    ac(-73.7835, 40.6450, 0, 6, 'on_ground', 'large', 'NKS1408', 0, 500),
    // Climbing and descending traffic at different heights (attr1 = altitude in metres), so tilted
    // views show planes above the ground with a line down to it.
    ac(-73.9005, 40.7735, 45, 110, 'airborne', 'large', 'DAL845', 900, 6000),
    ac(-73.8305, 40.7455, 224, 95, 'airborne', 'small', 'RPA3320', 1500, 6000),
    ac(-73.9605, 40.7125, 90, 140, 'airborne', 'heavy', 'UAE201', 2600, 6000),
    ac(-73.9455, 40.6805, 314, 120, 'airborne', 'large', 'JBU615', 1900, 6000),
    // Helicopters: Downtown Manhattan Heliport tours.
    // (Category rotorcraft; slow and airborne would draw them as helicopters even without one.)
    ac(-74.0118, 40.6992, 200, 18, 'airborne', 'rotorcraft', 'N407NY', 150, 2500),
    ac(-74.0085, 40.7004, 205, 12, 'airborne', 'rotorcraft', 'N350TC', 60, 900),
  ];
}

function citibike(): SceneObject[] {
  const out: SceneObject[] = [];
  const centre: [number, number] = [-73.9903, 40.7359]; // Union Square
  let k = 0;
  for (let gx = -3; gx <= 3; gx++) {
    for (let gy = -3; gy <= 3; gy++) {
      if ((gx * 7 + gy * 3 + 21) % 4 === 0) continue;
      const [x, y] = along(centre[0], centre[1], ST, gx * 170 + ((gy * 37) % 40));
      const [lng, lat] = along(x, y, AVE, gy * 150 + ((gx * 29) % 50));
      const total = 19 + ((k * 13) % 30);
      const bikes = k % 11 === 3 ? 0 : k % 11 === 7 ? total : Math.round(total * (((k * 37) % 100) / 100));
      const kind = k % 17 === 5 ? 'station_offline' : bikes === 0 ? 'station_empty' : bikes === total ? 'station_full' : 'station_has_bikes';
      const off = kind === 'station_offline';
      out.push({ dataset: 'citibike', lng, lat, heading: 0, speed: 0, kind, route: `Union Sq area ${k + 1}`, attr1: off ? 0 : bikes, attr2: off ? 0 : total - bikes });
      k++;
    }
  }
  for (let e = 0; e < 6; e++) {
    const [lng, lat] = along(centre[0], centre[1], e * 61, 120 + e * 70);
    out.push({ dataset: 'citibike', lng, lat, heading: 0, speed: 0, kind: 'ebike', route: '', attr1: 1, attr2: 0 });
  }
  return out;
}

export function sampleScenes(): SceneObject[] {
  return [...midtown(), ...harbor(), ...airports(), ...citibike()];
}

const TIMES_SQUARE: [number, number] = [-73.9855, 40.758];

/**
 * A dense static dataset under live traffic, like the real 1M-row `taxi` load: `taxis`
 * pickups in a Gaussian (σ ≈ 350 m) around Times Square, plus Citi Bike stations and buses
 * on 7th Ave, Broadway and 42nd St. With 80 000 taxis the z16 tile holds ≈ 19 000 objects.
 */
export function timesSquare(taxis: number): SceneObject[] {
  const out: SceneObject[] = [];
  let seed = 7;
  const rand = () => (seed = (seed * 16807) % 2147483647) / 2147483647;
  const gauss = () => Math.sqrt(-2 * Math.log(rand() || 1e-12)) * Math.cos(2 * Math.PI * rand());
  for (let k = 0; k < taxis; k++) {
    const [x, y] = along(TIMES_SQUARE[0], TIMES_SQUARE[1], ST, gauss() * 350);
    const [lng, lat] = along(x, y, AVE, gauss() * 350);
    out.push({ dataset: 'taxi', lng, lat, heading: 0, speed: 0, kind: k % 3 ? 'cash' : 'credit', route: ['CMT', 'VTS', 'DDS'][k % 3]!, attr1: 1 + (k % 7) * 0.8, attr2: 6 + (k % 9) * 2.5 });
  }
  // Citi Bike stations on the side streets, metres [east, north] of Times Square.
  const stations: [number, number, number][] = [[-35, -20, 12], [40, 30, 3], [-60, 55, 0], [20, -60, 21], [90, -10, 8], [-15, 110, 15]];
  stations.forEach(([e, n, bikes], k) => {
    const [x, y] = along(TIMES_SQUARE[0], TIMES_SQUARE[1], ST, e);
    const [lng, lat] = along(x, y, AVE, n);
    const docks = Math.max(0, 27 - bikes);
    out.push({ dataset: 'citibike', lng, lat, heading: 0, speed: 0, kind: bikes ? 'station_has_bikes' : 'station_empty', route: `Times Sq ${k + 1}`, attr1: bikes, attr2: docks });
  });
  const bus = (e: number, n: number, heading: number, route: string, kind: string): SceneObject => {
    const [x, y] = along(TIMES_SQUARE[0], TIMES_SQUARE[1], ST, e);
    const [lng, lat] = along(x, y, AVE, n);
    return { dataset: 'mta_bus', lng, lat, heading, speed: 2, loopM: 120, kind, route, attr1: 0 };
  };
  out.push(bus(-10, 50, AVE + 180, 'M7', 'local'), bus(15, -10, AVE + 180, 'M104', 'local'), bus(-60, -40, ST, 'M42', 'local'), bus(50, -45, ST + 180, 'M42', 'local'));
  return out;
}
