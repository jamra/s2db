import type { DatasetInfo } from '../api/types';
import { datasetRows, type DatasetRow, type DatasetSelection } from '../datasets';
import { cssColor } from '../layers/palette';
import { iconDataUrl } from '../icons/atlas';
import { LEGEND_VARIANT } from '../icons/variants';

export type DatasetEvents = {
  onDataset: (name: string, on: boolean) => void;
  onKind: (name: string, kind: string, shown: boolean) => void;
  onFlag: (name: string, flag: string, on: boolean) => void;
};

function el<K extends keyof HTMLElementTagNameMap>(tag: K, attrs: Record<string, string> = {}, ...children: (Node | string)[]) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
  e.append(...children);
  return e;
}

type RowEls = { root: HTMLElement; toggle: HTMLInputElement; meta: HTMLElement; sub: HTMLElement | null; subInputs: HTMLInputElement[] };

/**
 * Dataset list from /api/datasets: a toggle, colour swatch (the map legend), live/static
 * badge, row count and last update per dataset, plus optional kind sub-filters. Rows are
 * rebuilt only when the dataset list changes, so focus and hover survive the 2 s refresh.
 */
export class DatasetList {
  readonly root: HTMLElement;
  private body: HTMLElement;
  private rows = new Map<string, RowEls>();
  private shape = '';

  constructor(private readonly ev: DatasetEvents) {
    this.body = el('div', { class: 'datasets' }, el('p', { class: 'hint' }, 'Loading datasets…'));
    this.root = el(
      'fieldset',
      { class: 'group', id: 'datasets-group' },
      el('legend', {}, 'Datasets'),
      this.body,
      el('p', { class: 'hint' }, 'Points are coloured by dataset; buses, cabs, ships, aircraft and Citi Bike are drawn as pictures at street zoom. Density sums the shown datasets; kind filters apply to points, zone counts and kNN.'),
    );
  }

  update(datasets: DatasetInfo[] | null, sel: DatasetSelection, unavailable: string | null): void {
    if (!datasets) {
      this.shape = '';
      this.rows.clear();
      this.body.replaceChildren(el('p', { class: 'hint' }, unavailable ?? 'Loading datasets…'));
      return;
    }
    const rows = datasetRows(datasets, sel);
    const shape = rows.map((r) => `${r.name}:${r.title}:${r.kinds.length}:${r.flags.length}`).join('|');
    if (shape !== this.shape) {
      this.shape = shape;
      this.rows.clear();
      this.body.replaceChildren(...(rows.length ? rows.map((r) => this.build(r)) : [el('p', { class: 'hint' }, 'No datasets yet.')]));
    }
    for (const r of rows) this.refresh(r);
  }

  private build(r: DatasetRow): HTMLElement {
    const toggle = el('input', { type: 'checkbox', 'data-dataset': r.name }) as HTMLInputElement;
    toggle.addEventListener('change', () => this.ev.onDataset(r.name, toggle.checked));
    // Datasets drawn as pictures show their picture, framed in the dataset colour.
    const legend = LEGEND_VARIANT[r.name];
    const swatch = legend
      ? el('span', { class: 'swatch has-icon', style: `border-color: ${cssColor(r.color)}; background-image: url("${iconDataUrl(legend, 24)}")`, 'aria-hidden': 'true' })
      : el('span', { class: 'swatch', style: `background: ${cssColor(r.color)}`, 'aria-hidden': 'true' });
    const badge = el('span', { class: `badge ${r.live ? 'live' : 'static'}` }, r.live ? 'live' : 'static');
    const meta = el('div', { class: 'ds-meta' });
    const subInputs: HTMLInputElement[] = [];
    let sub: HTMLElement | null = null;
    if (r.kinds.length || r.flags.length) {
      sub = el('div', { class: 'ds-sub' });
      for (const k of r.kinds) {
        const input = el('input', { type: 'checkbox', 'data-subfilter': `${r.name}:kind:${k.value}` }) as HTMLInputElement;
        input.addEventListener('change', () => this.ev.onKind(r.name, k.value, input.checked));
        subInputs.push(input);
        sub.append(el('label', {}, input, k.label));
      }
      for (const f of r.flags) {
        const input = el('input', { type: 'checkbox', 'data-subfilter': `${r.name}:${f.id}` }) as HTMLInputElement;
        input.addEventListener('change', () => this.ev.onFlag(r.name, f.id, input.checked));
        subInputs.push(input);
        sub.append(el('label', {}, input, f.label));
      }
    }
    const root = el(
      'div',
      { class: 'ds-row', 'data-row': r.name },
      el('label', { class: 'row ds-head', title: r.name }, toggle, swatch, el('span', { class: 'ds-title' }, r.title), badge),
      meta,
      ...(sub ? [sub] : []),
    );
    this.rows.set(r.name, { root, toggle, meta, sub, subInputs });
    return root;
  }

  private refresh(r: DatasetRow): void {
    const e = this.rows.get(r.name)!;
    e.toggle.checked = r.enabled;
    e.root.classList.toggle('off', !r.enabled);
    e.meta.textContent = `${r.count} · ${r.updated}`;
    if (e.sub) e.sub.hidden = !r.enabled;
    const checks = [...r.kinds.map((k) => k.checked), ...r.flags.map((f) => f.checked)];
    e.subInputs.forEach((input, i) => (input.checked = checks[i]!));
  }
}
