<script lang="ts">
  import { text, type Frame } from '$lib/dashboards';
  import type { DashboardPanel } from '$lib/api';
  let {
    panel,
    data,
    local = false,
  }: { panel: DashboardPanel; data: Frame; local?: boolean } = $props();
  const opts = $derived(panel.options ?? {});
  const x = $derived(
    Math.max(0, data.cols.indexOf(opts.timeField || opts.categoryField || opts.xField || '')),
  );
  const fields = $derived(
    opts.valueFields?.length
      ? opts.valueFields
      : [
          opts.valueField ||
            opts.yField ||
            data.cols[panel.kind === 'stat' ? 0 : Math.min(1, data.cols.length - 1)],
        ],
  );
  const palette = ['#2682cf', '#16a085', '#e89233', '#9c6bdd', '#e65976'];
  const safeColor = (c: string | undefined, fallback: string) =>
    typeof c === 'string' && /^(?:#[a-f0-9]{3,8}|[a-z]+)$/i.test(c) ? c : fallback;
  const y = $derived(data.cols.indexOf(opts.yField || ''));
  const series = $derived.by(() =>
    fields.map((field, i) => {
      const j = data.cols.indexOf(field);
      const rule = panel.overrides?.find((o) => o.match.field === field);
      const all = data.rows.map((row) => {
        const label = text(row[x]);
        const value = text(row[j]);
        const position =
          panel.kind === 'timeseries'
            ? Date.parse(label)
            : panel.kind === 'scatter'
              ? Number(label)
              : 0;
        return {
          label,
          category: text(row[y]),
          value: value === '' ? NaN : Number(value),
          position,
        };
      });
      const points = all
        .filter((p) => Number.isFinite(p.value) && Number.isFinite(p.position))
        .sort((a, b) => a.position - b.position);
      return {
        points,
        // one entry for each row, so that every series keeps a category at the same index
        slots: all.map((p) => (Number.isFinite(p.value) ? p.value : null)),
        label: rule?.displayName || field,
        color: safeColor(rule?.color, palette[i % palette.length]),
        unit: rule?.unit,
        decimals: rule?.decimals,
      };
    }),
  );
  const primary = $derived(series[0]);
  const points = $derived.by(() => {
    if (panel.kind !== 'histogram' || !primary.points.length) return primary.points;
    const ns = primary.points.map((p) => p.value);
    const min = Math.min(...ns),
      count = Math.max(1, Math.min(100, opts.bucketCount ?? 10)),
      size = (Math.max(...ns) - min || 1) / count;
    const bins = Array.from({ length: count }, (_, i) => ({
      label: (min + i * size).toPrecision(3),
      value: 0,
      position: i,
    }));
    for (const n of ns) bins[Math.min(count - 1, Math.floor((n - min) / size))].value++;
    return bins;
  });
  const bars = $derived(
    panel.kind === 'histogram'
      ? points.map((p) => ({ label: p.label, values: [p.value] }))
      : data.rows.map((row, i) => ({
          label: text(row[x]),
          values: series.map((s) => s.slots[i]),
        })),
  );
  const matrix = $derived.by(() => {
    const columns = new Map<string, number>();
    const rows = new Map<string, number>();
    for (const p of primary.points) {
      if (!columns.has(p.label)) columns.set(p.label, columns.size);
      if (!rows.has(p.category)) rows.set(p.category, rows.size);
    }
    return { columns, rows, width: 572 / columns.size, height: 140 / rows.size };
  });
  const bounds = $derived.by(() => {
    const list = panel.kind === 'histogram' ? [points] : series.map((s) => s.points);
    let min = 0,
      max = 0,
      start = Infinity,
      end = -Infinity;
    for (const row of list)
      for (const p of row) {
        min = Math.min(min, p.value);
        max = Math.max(max, p.value);
        start = Math.min(start, p.position);
        end = Math.max(end, p.position);
      }
    return { min: opts.min ?? min, max: opts.max ?? (max || 1), start, end };
  });
  const value = $derived(points.at(-1)?.value);
  const barred = $derived(['bar', 'bargauge', 'histogram'].includes(panel.kind));
  const empty = $derived(barred ? series.every((s) => !s.points.length) : value == null);
  const threshold = $derived(
    panel.thresholds?.filter((t) => value != null && value >= t.value).at(-1),
  );
  const color = $derived(safeColor(threshold?.color, primary.color));
  const scale = (n: number) => (n - bounds.min) / (bounds.max - bounds.min || 1);
  const px = (n: number) => 14 + ((n - bounds.start) * 572) / (bounds.end - bounds.start || 1);
  const py = (n: number) => 154 - scale(n) * 140;
  const date = (t: number) =>
    new Date(t).toLocaleString(undefined, { timeZone: local ? undefined : 'UTC' });
</script>

{#if empty}<p class="faint">No numeric results for the selected fields.</p>
{:else if value != null && (panel.kind === 'stat' || panel.kind === 'gauge')}
  <div class="stat" style:color>
    <strong
      >{value.toLocaleString(undefined, {
        minimumFractionDigits: primary.decimals,
        maximumFractionDigits: primary.decimals ?? 6,
      })}</strong
    >
    {primary.unit ?? ''}
    {#if panel.kind === 'gauge'}<meter min={bounds.min} max={bounds.max} {value}></meter>{/if}
    <span>{primary.label} {threshold?.label ?? threshold?.state ?? ''}</span>
  </div>
{:else if barred}
  {#each bars as bar}<div class="bar">
      <span>{bar.label}</span>
      <div>
        {#each bar.values as n, i}
          {#if n != null}<div class="track">
              <i
                style:background-color={panel.kind === 'histogram' ? color : series[i].color}
                style:left={Math.min(scale(0), scale(n)) * 100 + '%'}
                style:width={Math.abs(scale(n) - scale(0)) * 100 + '%'}
              ></i>
            </div>{/if}
        {/each}
      </div>
      <b>{bar.values[0] ?? '–'}</b>
    </div>{/each}
{:else}
  <svg viewBox="0 0 600 165" role="img" aria-label={panel.title}>
    {#each [0, 1, 2, 3, 4] as n}<line
        x1="12"
        x2="588"
        y1={14 + n * 35}
        y2={14 + n * 35}
        stroke="currentColor"
        opacity=".12"
      />{/each}
    {#each panel.thresholds ?? [] as t}<line
        x1="12"
        x2="588"
        y1={py(t.value)}
        y2={py(t.value)}
        stroke={safeColor(t.color, 'currentColor')}
        stroke-dasharray="6 4"
      />{/each}
    {#each series as s}
      {#if panel.kind === 'timeseries'}<polyline
          points={s.points.map((p) => px(p.position) + ',' + py(p.value)).join(' ')}
          stroke={s.color}
          stroke-width="2.5"
          fill="none"
        />{/if}
      {#each s.points as p}
        {#if panel.kind === 'heatmap'}<rect
            x={14 + (matrix.columns.get(p.label) ?? 0) * matrix.width}
            y={14 + (matrix.rows.get(p.category) ?? 0) * matrix.height}
            width={matrix.width}
            height={matrix.height}
            fill={s.color}
            opacity={scale(p.value)}><title>{p.label} · {p.category} · {p.value}</title></rect
          >
        {:else if panel.kind === 'scatter' || s.points.length < 300}<circle
            cx={px(p.position)}
            cy={py(p.value)}
            r="3"
            fill={s.color}><title>{p.label} · {p.value}</title></circle
          >{/if}
      {/each}
    {/each}
  </svg>
  <div class="axis">
    <span>{panel.kind === 'timeseries' ? date(bounds.start) : points[0].label}</span><span
      >{panel.kind === 'timeseries' ? date(bounds.end) : points.at(-1)?.label}</span
    >
  </div>
{/if}
{#if series.length > 1}{#each series as s}<span style:color={s.color}
      >● {s.label}
    </span>{/each}{/if}

<style>
  .stat {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    min-height: 100px;
  }
  .stat strong {
    font-size: var(--fs-display);
    font-weight: 600;
    letter-spacing: -0.04em;
  }
  .stat span {
    font-size: var(--fs);
  }
  .bar {
    display: grid;
    grid-template-columns: minmax(3rem, 1fr) 3fr auto;
    gap: var(--sp-2-5);
    align-items: center;
    margin-block: var(--sp-2);
  }
  .bar span {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .track {
    background: var(--surface-3);
    height: 14px;
    position: relative;
  }
  .track i {
    display: block;
    height: 100%;
    position: absolute;
    border-radius: var(--r-sm);
  }
  svg {
    width: 100%;
    max-height: 260px;
  }
  .axis {
    display: flex;
    justify-content: space-between;
    font-size: var(--fs-sm);
    color: var(--text-2);
  }
</style>
