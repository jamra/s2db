# Vehicle icons

At street zoom the map draws each object of a known dataset as a top-down picture of the real
thing instead of a dot: MTA buses in their liveries, 2010 yellow cabs, ships by hull type
(the Staten Island Ferry in its orange), aircraft by silhouette (with an airline colour on the
fin), and Citi Bike stations showing how full they are. Everything is drawn by hand in
`src/icons/shapes.ts` as SVG path data. Reference photos and spec sheets were used for shape,
proportions and colour only. No logos, trademarks or traced images are used.

![All icon variants](screenshots/10-icons-gallery.png)

## How it works

| Piece | Where |
|---|---|
| Kind / route / attrs → variant, true sizes, pixel minimums, metres → pixels | `src/icons/variants.ts` (pure, tested in `src/icons/icons.test.ts`) |
| The drawings (SVG path data in metres, nose / bow up) | `src/icons/shapes.ts` |
| One icon atlas for every variant and airline accent, rasterised once with `Path2D` | `src/icons/atlas.ts` |
| Layers: true-scale vehicles (flat and 3D), screen-size markers, bunched-bus rings, aircraft altitude lines | `src/layers/vehicles.ts` |
| Variant → 3D model, tint, orientation, scale, flat → 3D zoom threshold | `src/icons/models.ts` (pure, tested in `src/icons/models.test.ts`) |
| The glTF models and the script that builds them | `public/models/*.glb`, `scripts/gen-models.ts` + `scripts/models/` (`npm run models`) |

- **Variant.** Chosen per object from its dataset and fields. The variant tables below give the rules. Datasets
  without a picture (311, collisions, unknown names) keep the coloured dots.
- **True scale.** Vehicles are an `IconLayer` with `sizeUnits: 'meters'` and `billboard: false`. Each icon
  lies flat on the map at its real length, rotated by `heading` (clockwise from north, so
  `angle = -heading`), and turns and tilts with the map.
- **Minimum size.** deck.gl's `IconLayer` has one `sizeMinPixels` per layer. `VehicleIconLayer` patches the
  vertex shader to take a per-instance minimum (`getMinPixels`), so a zoomed-out cab (8 px)
  stays smaller than a bus (13 px), an artic (17 px) or a container ship (30 px). Each
  icon switches to true scale once its real length exceeds its minimum. For example, a
  40 ft bus becomes true scale at about z16.2 in Manhattan (`trueScaleZoom`).
- **Density at low zoom.** Unchanged: tiles still switch between S2 density cells and points
  by zoom and count (`src/tiles/loader.ts`). Pictures only replace the points.
- **Citi Bike stations.** Screen-size markers (18 px, not rotated) in a second `IconLayer`.
- **Bunched buses.** `attr1 = 1` buses get a faint orange ring, 8 m with a 9 px minimum.
- **Heading-less taxis.** The taxi loader sends heading 0 for pickups. Rather than pointing every cab due north
  across the street grid, cabs with heading 0 and speed 0 are drawn parked along Manhattan's
  avenues (29° east of true north). Everything else uses its real heading.
- **Colours and legend.** In the panel, each pictured dataset shows its icon framed in the dataset colour. Taxis
  now take the yellow categorical slot (aircraft moved to purple) so the swatch matches the
  cabs. Tooltips add a "Drawn as" row naming the picture.
- **Performance.** All vehicles of a tile are one instanced draw call over one shared
  atlas texture. The texture is uploaded once from the deck device in `main.ts`, about
  2048 × 1160 px. Attributes are binary typed arrays cached per points batch. There are no
  DOM elements or per-object images.

### 3D models

Ten low-poly models (boxes, prisms and cylinders, 100–400 triangles each), built by
`npm run models` from `scripts/models/vehicles.ts` and checked in as GLB: `taxi`, `bus`,
`bus_artic`, `cargo`, `tanker`, `ferry`, `boat`, `jet`, `prop`, `heli`. No third-party
assets.

- **One model per type.** `MODEL_OF` maps each variant to a model (a 40 ft local, SBS and express
  coach share `bus`; cabs, cars and airport vehicles share `taxi`; narrowbody, widebody and
  regional jets share `jet`). Variants differ by true size and by tint: body panels are white
  and the instance colour (`modelTint`) multiplies them, glass and wheels stay dark.
- **Unit-normalised.** Every model is 1 wide (beam / wingspan) and 1 long, nose at −z, with
  height in units of length, so a layer scales it by `[width, length, length]` metres from the
  same `VEHICLES` table the flat icons use. The generator checks nothing leaves the unit box.
- **Loaded once.** `loadVehicleModels()` fetches and parses each GLB once; every tile's
  `ScenegraphLayer` (one per model type present) shares the parsed glTF.
- **Flat picture → 3D model.** A variant is drawn as a model from the zoom where its true length
  is 1.5 × its minimum pixel size (`modelZoom`): container ships from about z12, airliners
  from about z15.7, buses from z16.5, cabs from z16.6 in Manhattan. Below that the flat icon
  (held at its minimum size) is used, as before. The switch follows the zoom live (a render is
  scheduled when the set of model variants changes), and the picture data is cached per
  batch and per set.
- **Picking.** Models are pickable like the flat icons; the tooltip maps a picked instance back
  to its batch row (`pickedRow`, sub-layer ids `…-model-<name>`) and still says what it is drawn as.
- **Lighting.** `_lighting: 'pbr'` with a `LightingEffect` (ambient plus a sun in the south-east, the
  direction the basemap's building light uses).
- **Aircraft altitude.** The aircraft feed already writes barometric (else geometric) altitude in metres to
  `attr1` (0 when it has none) and the on-ground flag to `attr2`, so the API needs no new
  column; the web client derives the height (`altitudeM`): on the ground, missing, zero or negative
  → 0, else `attr1`. Flat icons and models are placed at that height, and above 15 m a thin line
  joins each aircraft to the point on the ground below.

### Variant tables

**`mta_bus`** (PR #5: `kind` = local / sbs / express / shuttle / bus, `route` = route id,
`attr1` = bunched)

| Data | Picture |
|---|---|
| `express`, or a route starting `X`, `BM`, `BXM`, `QM`, `SIM` | 45 ft express coach (MCI D4500CT / Prevost X3-45) |
| `sbs` or a route ending `+` | 60 ft articulated bus, SBS livery. `S79+`, `Q52+`, `Q53+` and `B82+` get a 40 ft SBS bus. |
| local routes that normally run artics: M15, M101, M102, M103, Bx12, Bx41, B44, B46, Q44, Q58 | 60 ft articulated bus, local livery |
| anything else (local, shuttle, no route) | 40 ft bus (New Flyer XD40 / Nova LFS), local livery |

The route lists come from the fleet assignments described in the sources below. They are a
best effort: the feed doesn't say which bus model is on a trip.

**`ais`** (`kind` from the AIS ship type, `route` = vessel name)

| Data | Picture |
|---|---|
| vessel name is a Staten Island Ferry boat (or contains "STATEN ISLAND") | Ollis-class double-ended ferry, orange (any `kind`) |
| `cargo` | container ship |
| `tanker` | product tanker |
| `tug` | harbor tug |
| `passenger` | NYC Ferry-style catamaran |
| `pleasure` | motor yacht |
| `other`, `""`, unknown | workboat |

**`aircraft` / `opensky`** (`kind` = ADS-B emitter category name or `unknown`, `route` = callsign,
`attr1` = altitude, `attr2` = 1 on the ground; older data had `kind` = airborne / on_ground)

| Data | Picture |
|---|---|
| ADS-B emitter category in `kind`, by name (`light`, `small`, `large`, `high_vortex`, `heavy`, `rotorcraft`, `ground_vehicle`, …), OpenSky number or DO-260 code | light → Cessna, small → regional jet, large / high_vortex → narrowbody, heavy → widebody, rotorcraft → helicopter, ground_vehicle → service van |
| airborne (`kind` = airborne, or on_ground flag `attr2` = 0 in the category schema) and slower than 26 m/s (~50 kt) | helicopter (no fixed-wing aircraft flies that slowly) |
| N-number or other non-airline callsign | light aircraft (Cessna 172) |
| regional operator (RPA, EDV, ENY, SKW, ASH, PDT, JIA, GJS, CPZ, QXE) | regional jet (E175) |
| long-haul-only carrier (BAW, VIR, AFR, DLH, KLM, UAE, …) | widebody (787-class) |
| other airline callsign, or none | narrowbody (A320 / 737) |

Airline accents (fin, and engines where the livery has them) for JBU, DAL, EDV, AAL, ENY, UAL,
SWA, NKS and BAW. Spirit (NKS) also gets its yellow fuselage, and American its bare-metal
grey. The aircraft feed puts the category name in `kind` (OpenSky `extended=1`) and on_ground
in `attr2`; PR #9 had `kind` = airborne/on_ground. `unknown` and airborne/on_ground fall back to
the callsign and speed rules.
Live overnight, only 29 of 350 aircraft sightings over NYC (8%, all one aircraft) carried a
category, so the fallback matters.

**`citibike`** (`kind` = station_has_bikes / empty / full / offline / ebike, `attr1` bikes,
`attr2` docks): a blue station marker whose inner disc fills with solid blue for bikes and
light blue for free docks. The fill is quantised to eighths, and "some bikes" never rounds to
empty or full. Offline stations are grey with a bar. Dockless e-bikes are a bike glyph with a
charge bolt.

**`taxi`**: a 2010 Ford Crown Victoria cab. **`sim`**: a generic grey car.

### Liberties taken

- **Bus side colours.** A bus seen straight from above shows only its roof. The livery's side colour is drawn as
  a band along each long edge, and the front and rear caps carry the front and rear colours.
  The bands are exaggerated (0.34 m) so the livery reads at 15–30 px.
- **Aircraft fins.** The fin is seen edge-on from above. It is drawn about twice its real
  thickness so the airline colour is visible.
- **Container colours.** Container ships carry a fixed pseudo-random pattern of container
  colours.

## Research: what the real vehicles look like

Dimensions are length × width (beam / wingspan) as seen from above. "Unverified" means no
authoritative source was found, and the value is an estimate from photos.

### MTA buses

| Model | Length | Width | Plan-view notes |
|---|---|---|---|
| New Flyer Xcelsior XD40 / XDE40 / XE40 | 12.5 m (41 ft over bumpers) | 2.59 m (102 in) | Rounded rectangle. A long battery / HVAC fairing on hybrids and electrics, and an equipment pod over the rear third. |
| Nova Bus LFS 40 ft | ~12.2 m | 2.59 m | Similar, squarer front. |
| New Flyer XD60 (articulated; MTA was the launch customer) | 18.5 m (60 ft 10 in) | 2.59 m | Front section ~11 m and rear ~7 m, joined by a pleated turntable joint (~1 m). |
| Nova LFS Artic | ~18.9 m | 2.59 m | Same layout. |
| MCI D4500CT (express) | 13.84 m (45.4 ft) | 2.59 m | Long coach with a smooth roof, small HVAC fairing and 3 axles. |
| Prevost X3-45 Commuter (express) | 13.72 m (45 ft) | 2.58 m | Same shape with a rounder front. |

**Liveries**

- **2016 livery** (since May 2016, first on the Q10). Navy blue front and sides, a light-blue and
  yellow wave along the sides, and a yellow rear. It replaced the white body with a blue stripe used since the late
  1970s. The roof is white / light grey with grey equipment pods (from photos).
  Approximate colours: navy `#1b2f6b`, light blue `#4fa3d9`, yellow `#f5c400` (unverified hexes).
- **Select Bus Service.** A light-blue and white wrap below the windows, over the same base,
  and "+Select Bus" on the destination sign. Teal / light blue approx. `#2bb0d6`.
- **Express coaches.** Dark blue and teal geometric scheme with a yellow diagonal accent.
  Older coaches are white with a blue stripe.
- **Route ids.** Local routes are a borough prefix plus number (B, Bx, M, Q, S). SBS route ids end in `+` in
  the GTFS feed (also the rule used by the `mta_bus` feeder). Express prefixes are X, BM,
  BxM, QM and SIM.

### Aircraft

| Type | Length | Wingspan | Plan-view notes |
|---|---|---|---|
| Airbus A320 | 37.57 m | 35.80 m | ~25° sweep, two underwing engines close to the fuselage, sharklets on the neo |
| Airbus A321 | 44.51 m | 35.80 m | A320 wing, longer fuselage |
| Boeing 737-800 | 39.47 m | 35.79 m (winglets) | ~25° sweep |
| Embraer E175 | 31.67 m | 26.0 m | Two underwing engines, winglets |
| Bombardier CRJ900 | 36.2 m | 24.9 m | Rear-mounted engines, T-tail |
| Dash 8 Q400 | 32.83 m | 28.42 m | Straight high wing, two turboprops with six-blade props, T-tail |
| Boeing 777-300ER | 73.86 m | 64.80 m | Very large engines, raked tips |
| Airbus A350-900 | 66.80 m | 64.75 m | Curved winglets |
| Boeing 787-9 | 62.81 m | 60.12 m | Long flexible raked wing, chevron nacelles |
| Cessna 172 | 8.28 m | 11.00 m | Straight high wing wider than the plane is long, nose propeller |

| Helicopter | Length (rotors turning) | Rotor | Notes |
|---|---|---|---|
| Sikorsky S-76C++ | 16.0 m | 13.41 m | 4 blades |
| Bell 407 | 12.70 m | 10.67 m | 4 blades (the model drawn) |
| Airbus H125 / AS350 B3 | 10.93 m (fuselage) | 10.7 m | 3 blades; common Downtown Manhattan Heliport tour type |
| Robinson R44 | 11.66 m | 10.0 m | 2 blades |

**OpenSky emitter categories** (state vector index 17, `extended=1`): 0 no information,
1 no category, 2 light, 3 small, 4 large, 5 high-vortex large (757), 6 heavy, 7 high
performance, 8 rotorcraft, 9 glider, 10 lighter-than-air, 11 parachutist, 12 ultralight,
13 reserved, 14 UAV, 15 space, 16 surface emergency vehicle, 17 surface service vehicle,
18–20 obstacles.

**Airline colours** (approximate, unverified; colours only, no logos):
- JetBlue: tail blues `#003876` / `#0033a0`.
- Delta: red `#c8102e` and navy `#003366`.
- American: bare-metal grey fuselage, blue `#0078d2`.
- United: navy `#002244` and blue `#0033a0`.
- Southwest: blue `#304cb2` and red `#c4122f`.
- Spirit: yellow `#ffe600`.
- British Airways: navy `#01295c` and blue `#075aaa`.
- Republic and Endeavor fly in partner colours (Endeavor is Delta Connection).

### Ships in New York Harbor

- **Staten Island Ferry.**
  - Ollis class (*SSG Michael H. Ollis*, *Sandy Ground*, *Dorothy Day*): 97.5 m × 21.3 m
    (320 × 70 ft).
  - Molinari class: 94 × 21.3 m.
  - Barberi class (*Samuel I. Newhouse*): 94 × 21.3 m.
  - Plan view: double-ended, symmetric, with pilot houses at both ends. Orange approx.
    `#f26b21` (no official code found).
- **NYC Ferry.**
  - 85 ft class: 26.0 × 8.0 m aluminium catamaran (Incat Crowther design).
  - Rockaway class: 29.6 × 8.5 m.
  - Plan view: two hulls and a single cabin with the wheelhouse forward. White with navy
    and teal trim (unverified hexes).
- **Container ships at Port Newark / Elizabeth.**
  - Typical size: 300–366 m × 43–51 m. *CMA CGM Theodore Roosevelt*, the first ultra-large ship under the raised
    Bayonne Bridge, is 366 × 48 m.
  - Plan view: a pointed bow, a deck grid of multicoloured containers, and the bridge across
    the beam.
  - The icon uses 300 × 48 m.
- **Product tanker (MR).** ~183 × 32 m. Rounded bow, deck pipe run and midships manifold,
  white accommodation aft. Deck red-brown or green (typical).
- **Harbor tugs.**
  - Moran's ASD tractor tugs (e.g. *JRT Moran*): 27–28 × 11.6–12.2 m. Black stack with a white
    "M" (the "M" is not drawn).
  - McAllister: ~30 × 12 m. Black hull with a yellow stripe and a red deckhouse.
  - Plan view: short, wide, ringed by fenders, with the deckhouse forward and the towing gear
    aft.
  - The icon uses 30 × 11 m.
- **Motor yacht.** ~10–15 m × 3.5–4.5 m. Pointed bow, square transom, cabin amidships,
  teak cockpit.
- **AIS ship types** (what the `ais` feeder maps to `kind`):
  - 31–32 and 52: tug / tow
  - 36–37: sailing / pleasure
  - 60–69: passenger
  - 70–79: cargo
  - 80–89: tanker
  - 30 and 90–99: other

### Citi Bike

- **Colours.** Brand blue approx. `#015cab` (unverified), with light accent `#add5f5`. Classic
  bikes and docks are this blue. E-bikes are mostly grey with blue accents and a battery
  on the down tube.
- **Station from above.** A row of docks (~0.5–0.6 m each) with bikes parked perpendicular to it, and a
  kiosk at one end. It is drawn as a marker, because the feed has no station orientation or length.

### 2010 yellow cab: Ford Crown Victoria

- **Size.** 5.385 m × 1.96–1.99 m (212 × 78 in). P71 for 1998–2009, P7B for 2010–11.
  Crown Victorias were about 60% of yellow cabs in 2010.
- **Colour.** TLC rule (35 RCNY §67-07): "taxi yellow (Dupont M6284 or its equivalent)".
  Approx. `#f7b731`.
- **Markings and roof light.**
  - The 2007 markings put black-and-white checks on the rear quarters. They appear as small
    checks at the rear edges of the icon.
  - The rooftop light box (~1 m × 0.3 m) sits across the front of the roof.

## Screenshots (mock backend, headless Chromium + SwiftShader)

| Before (dots) | After |
|---|---|
| ![](screenshots/10-before-midtown.jpg) | ![](screenshots/10-after-midtown.jpg) |
| ![](screenshots/10-before-lga.jpg) | ![](screenshots/10-after-lga.jpg) |

- **Midtown buses and cabs:** ![](screenshots/10-icons-midtown.jpg)
- **34th St SBS artic, with tooltip:** ![](screenshots/10-icons-midtown-tooltip.jpg)
- **Upper Bay:** Staten Island Ferry, container ship, tugs and helicopters. ![](screenshots/10-icons-harbor.jpg)
- **Staten Island Ferry close-up:** ![](screenshots/10-icons-si-ferry.jpg)
- **LaGuardia, Delta narrowbody with tooltip:** ![](screenshots/10-icons-lga.jpg)
- **JFK, British Airways widebody:** ![](screenshots/10-icons-jfk.jpg)
- **Citi Bike around Union Square:** ![](screenshots/10-icons-citibike.jpg)

Real backend (`s2db-server` built from this branch's merge with `main`, live Citi Bike GBFS and
OpenSky feeds):
- LaGuardia, real Delta jets at Terminal C gates: ![](screenshots/10-real-backend-lga.jpg)
- Real Citi Bike stations around Union Square: ![](screenshots/10-real-backend-citibike.jpg)

The mock backend (`mock/scenes.ts`) adds hand-placed rows on top of its random world. These
are buses on the Midtown avenues, harbor traffic, aircraft at LGA and JFK, and a Citi Bike
cluster.

## Sources

- MTA bus fleet: https://en.wikipedia.org/wiki/MTA_Regional_Bus_Operations_bus_fleet
- MTA Regional Bus Operations (2016 livery, route types): https://en.wikipedia.org/wiki/MTA_Regional_Bus_Operations
- Select Bus Service: https://en.wikipedia.org/wiki/Select_Bus_Service
- 2016 livery photo (XD60 #5400): https://commons.wikimedia.org/wiki/File:MTA_(2016_livery,_operated_by_MTA_Bus_Company)_New_Flyer_Xcelsior_XD60_5400.jpg
- CPTDB MTA roster: https://cptdb.ca/wiki/index.php/Metropolitan_Transportation_Authority
- New Flyer Xcelsior: https://en.wikipedia.org/wiki/New_Flyer_Xcelsior, https://cptdb.ca/wiki/index.php/New_Flyer_Industries_XD60
- MCI D-Series spec sheet: https://www.mcicoach.com/site-content/uploads/2023/01/MCI-D-Series-Commuter-Specs.pdf
- Prevost X3-45 Commuter spec sheet: https://prevostcar.com/sites/default/files/2021-10/x3-45_commuter_spec_sheet_eng_1.pdf
- OpenSky REST API (state vectors, category): https://openskynetwork.github.io/opensky-api/rest.html
- E-Jet family: https://en.wikipedia.org/wiki/Embraer_E-Jet_family
- CRJ700 series: https://en.wikipedia.org/wiki/Bombardier_CRJ700_series
- Sikorsky S-76: https://en.wikipedia.org/wiki/Sikorsky_S-76
- Bell 407: https://en.wikipedia.org/wiki/Bell_407
- AS350 / H125: https://en.wikipedia.org/wiki/Eurocopter_AS350_%C3%89cureuil
- Robinson R44: https://en.wikipedia.org/wiki/Robinson_R44
- Staten Island Ferry: https://en.wikipedia.org/wiki/Staten_Island_Ferry, https://www.nyc.gov/html/dot/html/ferrybus/ferry-facts.shtml
- Ollis class: https://professionalmariner.com/eastern-delivers-first-ollis-class-ferry-for-staten-island-service/
- NYC Ferry boats: https://www.marinelog.com/news/ceo-spotlight-a-tale-of-two-shipyards-2/, https://www.marinelink.com/news/hornblower-citywide421394
- CMA CGM Theodore Roosevelt: https://gcaptain.com/first-ultra-large-containership-call-kicks-off-big-ship-era-port-new-york-new-jersey/
- Moran fleet: https://www.morantug.com/fleet/, https://www.tugboatinformation.com/tug.cfm?id=3729
- McAllister colours: https://www.marinelink.com/news/mcallister-towing-legacy381753
- AIS ship types: https://navcen.uscg.gov/ais-class-a-reports
- Citi Bike: https://en.wikipedia.org/wiki/Citi_Bike, https://citibikenyc.com/how-it-works/meet-the-bikes
- Bike share station design: https://www.nycstreetdesign.info/furniture/bike-share-station
- TLC taxi paint rule §67-07: https://codelibrary.amlegal.com/codes/newyorkcity/latest/NYCrules/0-0-0-72148
- Taxicabs of New York City: https://en.wikipedia.org/wiki/Taxicabs_of_New_York_City
- Ford Crown Victoria: https://en.wikipedia.org/wiki/Ford_Crown_Victoria
