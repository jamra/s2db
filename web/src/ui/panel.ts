import type { Stats } from '../api/types';
import { BLUE_RAMP, ORANGE_RAMP, rampGradient } from '../layers/palette';
import type { AppState, LayerToggles } from '../state';
import { DatasetList, type DatasetEvents } from './datasets';

export type PanelEvents = DatasetEvents & {
  onToggle: (layer: keyof LayerToggles, on: boolean) => void;
  onMaxCells: (n: number) => void;
  onLive: (on: boolean) => void;
  onK: (k: number) => void;
  onClearKnn: () => void;
};

const fmt = (n: number | undefined) => (n === undefined ? '–' : n.toLocaleString('en-US'));

function el<K extends keyof HTMLElementTagNameMap>(tag: K, attrs: Record<string, string> = {}, ...children: (Node | string)[]) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
  e.append(...children);
  return e;
}

export class Panel {
  readonly root: HTMLElement;
  private banner: HTMLElement;
  private statsBody: HTMLElement;
  private infoBody: HTMLElement;
  private knnBody: HTMLElement;
  private densityLegend: HTMLElement;
  private zonesLegend: HTMLElement;
  private maxCellsOut: HTMLOutputElement;
  private datasetList: DatasetList;

  constructor(parent: HTMLElement, state: AppState, ev: PanelEvents) {
    this.banner = el('div', { class: 'banner', role: 'alert', hidden: '' });
    this.datasetList = new DatasetList(ev);

    const toggles = el('fieldset', { class: 'group' }, el('legend', {}, 'Layers'));
    const labels: Record<keyof LayerToggles, string> = { density: 'Density', points: 'Points', zones: 'Zones', plan: 'Plan' };
    for (const key of Object.keys(labels) as (keyof LayerToggles)[]) {
      const input = el('input', { type: 'checkbox', 'data-layer': key }) as HTMLInputElement;
      input.checked = state.toggles[key];
      input.addEventListener('change', () => ev.onToggle(key, input.checked));
      toggles.append(el('label', { class: 'row' }, input, labels[key]));
    }
    this.densityLegend = el('div', { class: 'legend' });
    this.zonesLegend = el('div', { class: 'legend' });
    toggles.append(this.densityLegend, this.zonesLegend);

    const slider = el('input', { type: 'range', min: '1', max: '64', step: '1', id: 'max-cells' }) as HTMLInputElement;
    slider.value = String(state.maxCells);
    this.maxCellsOut = el('output', { for: 'max-cells' }) as HTMLOutputElement;
    this.maxCellsOut.value = String(state.maxCells);
    slider.addEventListener('input', () => (this.maxCellsOut.value = slider.value));
    slider.addEventListener('change', () => ev.onMaxCells(Number(slider.value)));

    const live = el('input', { type: 'checkbox', id: 'live' }) as HTMLInputElement;
    live.checked = state.live;
    live.addEventListener('change', () => ev.onLive(live.checked));

    const k = el('input', { type: 'number', min: '1', max: '1000', step: '1', id: 'knn-k' }) as HTMLInputElement;
    k.value = String(state.k);
    k.addEventListener('change', () => {
      const v = Math.max(1, Math.min(1000, Math.round(Number(k.value) || 1)));
      k.value = String(v);
      ev.onK(v);
    });

    const query = el(
      'fieldset',
      { class: 'group' },
      el('legend', {}, 'Query'),
      el('label', { class: 'row', for: 'max-cells' }, 'max_cells', slider, this.maxCellsOut),
      el('label', { class: 'row' }, live, 'Live refresh (2 s, live datasets)'),
      el('label', { class: 'row', for: 'knn-k' }, 'kNN k', k),
      el('p', { class: 'hint' }, 'Alt/Option-click the map to find the k nearest objects.'),
    );

    const clear = el('button', { type: 'button' }, 'Clear');
    clear.addEventListener('click', () => ev.onClearKnn());
    this.knnBody = el('div', { class: 'kv' });
    const knn = el('fieldset', { class: 'group', id: 'knn-group', hidden: '' }, el('legend', {}, 'kNN'), this.knnBody, clear);

    this.statsBody = el('div', { class: 'kv' });
    this.infoBody = el('div', { class: 'kv' });

    this.root = el(
      'aside',
      { class: 'panel' },
      el('h1', {}, 's2db'),
      this.banner,
      this.datasetList.root,
      toggles,
      query,
      knn,
      el('fieldset', { class: 'group' }, el('legend', {}, 'Viewport plan'), this.statsBody),
      el('fieldset', { class: 'group' }, el('legend', {}, 'Server'), this.infoBody),
    );
    parent.append(this.root);
    this.update(state, { densityMax: null });
  }

  update(state: AppState, extra: { densityMax: number | null; datasetsError?: string | null }): void {
    this.datasetList.update(state.datasets, state.selection, extra.datasetsError ?? null);

    if (state.error) {
      this.banner.hidden = false;
      this.banner.textContent = state.error.unreachable
        ? 'API unreachable: is s2db-server running on :8080? (or use npm run dev:mock)'
        : state.error.message;
      this.banner.classList.toggle('down', state.error.unreachable);
    } else {
      this.banner.hidden = true;
    }

    const plan = state.plan?.stats;
    this.statsBody.replaceChildren(...kv(statsRows(plan)));

    const info = state.info;
    this.infoBody.replaceChildren(
      ...kv([
        ['Objects', fmt(info?.points)],
        ['Datasets', fmt(info?.datasets)],
        ['Simulation', info ? (info.sim.running ? `running (${fmt(info.sim.updates_per_sec)} updates/s)` : 'off') : '–'],
        ['Zones', fmt(info?.zones)],
        ['Version', info?.version ?? '–'],
      ]),
    );

    const knnGroup = this.root.querySelector<HTMLElement>('#knn-group')!;
    knnGroup.hidden = !state.knn;
    if (state.knn) {
      const r = state.knn.result;
      this.knnBody.replaceChildren(
        ...kv([
          ['Neighbours', fmt(r.length)],
          ['Nearest', r.length ? `${r.distance_m[0]!.toFixed(1)} m` : '–'],
          ['Farthest', r.length ? `${r.distance_m[r.length - 1]!.toFixed(1)} m` : '–'],
          ['Engine µs', fmt(state.knn.stats?.micros)],
        ]),
      );
    }

    legend(this.densityLegend, state.toggles.density, 'Objects per cell, shown datasets (log)', BLUE_RAMP, extra.densityMax);
    legend(this.zonesLegend, state.toggles.zones, 'Objects per zone in view (log)', ORANGE_RAMP, state.zoneCounts?.max ?? null);
  }
}

function statsRows(s: Stats | undefined): [string, string][] {
  return [
    ['Covering cells', fmt(s?.covering_cells)],
    ['Ranges', fmt(s?.ranges)],
    ['Seeks', fmt(s?.seeks)],
    ['Rows scanned', fmt(s?.rows_scanned)],
    ['Rows returned', fmt(s?.rows_returned)],
    ['Engine µs', fmt(s?.micros)],
  ];
}

function kv(rows: [string, string][]): HTMLElement[] {
  return rows.flatMap(([k, v]) => [el('span', { class: 'k' }, k), el('span', { class: 'v' }, v)]);
}

function legend(target: HTMLElement, visible: boolean, title: string, ramp: typeof BLUE_RAMP, max: number | null): void {
  target.hidden = !visible || max === null;
  if (target.hidden) return;
  target.replaceChildren(
    el('div', { class: 'legend-title' }, title),
    el('div', { class: 'legend-bar', style: `background: ${rampGradient(ramp)}` }),
    el('div', { class: 'legend-scale' }, el('span', {}, '1'), el('span', {}, fmt(max ?? 0))),
  );
}
