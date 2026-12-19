<script lang="ts">
  import { onMount, tick } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import Plotly, { type PlotLayout } from 'plotly.js-dist-min';
  import { baseLayout, fmtVal } from '$lib/chartUtils';
  import { recordingStatus } from '$lib/stores';
  import type { RecordingStatus, RideSummary, RideData } from '$lib/types';

  let rides = $state<RideSummary[]>([]);
  let selectedPath = $state<string | null>(null);
  let rideData = $state<RideData | null>(null);
  let loadingList = $state(false);
  let loadingRide = $state(false);
  let errorMsg = $state<string | null>(null);
  let confirmDeletePath = $state<string | null>(null);
  let isPickingDir = $state(false);

  // Chart container bindings
  let voltChart = $state<HTMLElement | null>(null);
  let currChart = $state<HTMLElement | null>(null);
  let powerChart = $state<HTMLElement | null>(null);
  let h2Chart = $state<HTMLElement | null>(null);
  let tempChart = $state<HTMLElement | null>(null);
  let driveChart = $state<HTMLElement | null>(null);

  const ridePlotlyOptions = {
    responsive: true,
    displayModeBar: true,
    displaylogo: false,
    modeBarButtonsToRemove: ['lasso2d', 'select2d']
  };

  function formatDuration(ms: number): string {
    const totalSec = Math.max(0, Math.floor((ms || 0) / 1000));
    const hrs = Math.floor(totalSec / 3600);
    const mins = Math.floor((totalSec % 3600) / 60);
    const secs = totalSec % 60;
    if (hrs > 0) {
      return `${hrs}:${String(mins).padStart(2, '0')}:${String(secs).padStart(2, '0')}`;
    }
    return `${String(mins).padStart(2, '0')}:${String(secs).padStart(2, '0')}`;
  }

  function formatFileSize(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  }

  function formatRideDate(iso: string): string {
    if (!iso) return '—';
    return iso.replace('T', ' ').slice(0, 19);
  }

  function hasH2Data(data: RideData | null): boolean {
    if (!data) return false;
    return data.source === 'can' || data.stats.max_h2_flow > 0 || data.stats.max_h2_total_volume > 0;
  }

  function buildRideLayout(yTitle: string, extra: Record<string, unknown> = {}): Partial<PlotLayout> {
    return {
      ...baseLayout,
      margin: { t: 12, r: 16, l: 48, b: 36 },
      xaxis: {
        type: 'date',
        gridcolor: '#27272a',
        zeroline: false,
        tickfont: { color: '#71717a' }
      },
      yaxis: {
        gridcolor: '#27272a',
        zeroline: false,
        tickfont: { color: '#71717a' },
        title: yTitle
      },
      legend: { orientation: 'h' as const, y: -0.22, x: 0.5, xanchor: 'center' },
      ...extra
    };
  }

  let renderToken = 0;

  function nextFrame(): Promise<void> {
    if (typeof requestAnimationFrame === 'undefined') {
      return Promise.resolve();
    }
    return new Promise((resolve) => requestAnimationFrame(() => resolve()));
  }

  async function renderCharts(data: RideData) {
    const token = ++renderToken;
    await tick();
    if (token !== renderToken) return;
    const xs = data.points.map((p) => p.t_iso.replace('T', ' '));

    const steps: Array<() => void> = [
      () => {
        if (voltChart) {
          Plotly.newPlot(
            voltChart,
            [
              { x: xs, y: data.points.map((p) => p.u_fc), type: 'scatter', mode: 'lines', name: 'U_FC (V)', line: { color: '#3b82f6', width: 2 } },
              { x: xs, y: data.points.map((p) => p.u_sc), type: 'scatter', mode: 'lines', name: 'U_SC (V)', line: { color: '#60a5fa', width: 1.5, dash: 'dot' } },
              { x: xs, y: data.points.map((p) => p.u_mc), type: 'scatter', mode: 'lines', name: 'U_MC (V)', line: { color: '#93c5fd', width: 1.5, dash: 'dash' } }
            ],
            buildRideLayout('Napięcie (V)'),
            ridePlotlyOptions
          );
        }
      },
      () => {
        if (currChart) {
          Plotly.newPlot(
            currChart,
            [
              { x: xs, y: data.points.map((p) => p.i_fc), type: 'scatter', mode: 'lines', name: 'I_FC (A)', line: { color: '#10b981', width: 2 } },
              { x: xs, y: data.points.map((p) => p.i_sc), type: 'scatter', mode: 'lines', name: 'I_SC (A)', line: { color: '#34d399', width: 1.5, dash: 'dot' } },
              { x: xs, y: data.points.map((p) => p.i_mc), type: 'scatter', mode: 'lines', name: 'I_MC (A)', line: { color: '#6ee7b7', width: 1.5, dash: 'dash' } }
            ],
            buildRideLayout('Prąd (A)'),
            ridePlotlyOptions
          );
        }
      },
      () => {
        if (powerChart) {
          Plotly.newPlot(
            powerChart,
            [
              { x: xs, y: data.points.map((p) => p.p_fc), type: 'scatter', mode: 'lines', name: 'P_FC (W)', line: { color: '#ec4899', width: 2 } },
              { x: xs, y: data.points.map((p) => p.p_sc), type: 'scatter', mode: 'lines', name: 'P_SC (W)', line: { color: '#f472b6', width: 1.5, dash: 'dot' } },
              { x: xs, y: data.points.map((p) => p.p_mc), type: 'scatter', mode: 'lines', name: 'P_MC (W)', line: { color: '#f9a8d4', width: 1.5, dash: 'dash' } }
            ],
            buildRideLayout('Moc (W)'),
            ridePlotlyOptions
          );
        }
      },
      () => {
        if (h2Chart && hasH2Data(data)) {
          Plotly.newPlot(
            h2Chart,
            [
              { x: xs, y: data.points.map((p) => p.h2_flow), type: 'scatter', mode: 'lines', name: 'Przepływ H₂ (Ln/min)', line: { color: '#06b6d4', width: 2 } },
              { x: xs, y: data.points.map((p) => p.h2_lp_pressure), type: 'scatter', mode: 'lines', name: 'Ciśnienie LP (bar)', yaxis: 'y2', line: { color: '#a855f7', width: 1.5, dash: 'dot' } }
            ],
            buildRideLayout('Przepływ H₂ (Ln/min)', {
              margin: { t: 12, r: 52, l: 48, b: 36 },
              yaxis2: {
                title: 'Ciśnienie LP (bar)',
                overlaying: 'y',
                side: 'right',
                gridcolor: 'transparent',
                tickfont: { color: '#a855f7' }
              }
            }),
            ridePlotlyOptions
          );
        }
      },
      () => {
        if (tempChart) {
          Plotly.newPlot(
            tempChart,
            [
              { x: xs, y: data.points.map((p) => p.temperature), type: 'scatter', mode: 'lines', name: 'Temperatura (°C)', line: { color: '#f59e0b', width: 2 } }
            ],
            buildRideLayout('Temp (°C)'),
            ridePlotlyOptions
          );
        }
      },
      () => {
        if (driveChart) {
          const hasSpeed = data.stats.max_speed > 0;
          const traces: Record<string, unknown>[] = [
            { x: xs, y: data.points.map((p) => p.rpm), type: 'scatter', mode: 'lines', name: 'RPM', line: { color: '#8b5cf6', width: 2 } }
          ];
          const extraLayout: Record<string, unknown> = {};
          if (hasSpeed) {
            traces.push({
              x: xs,
              y: data.points.map((p) => p.speed),
              type: 'scatter',
              mode: 'lines',
              name: 'Prędkość (km/h)',
              yaxis: 'y2',
              line: { color: '#22c55e', width: 1.8 }
            });
            extraLayout.margin = { t: 12, r: 52, l: 48, b: 36 };
            extraLayout.yaxis2 = {
              title: 'Prędkość (km/h)',
              overlaying: 'y',
              side: 'right',
              gridcolor: 'transparent',
              tickfont: { color: '#22c55e' }
            };
          }
          Plotly.newPlot(driveChart, traces, buildRideLayout('RPM', extraLayout), ridePlotlyOptions);
        }
      }
    ];

    for (let i = 0; i < steps.length; i++) {
      if (token !== renderToken) return;
      steps[i]();
      if (i + 1 < steps.length) {
        await nextFrame();
      }
    }
  }

  async function selectRide(path: string) {
    selectedPath = path;
    loadingRide = true;
    errorMsg = null;
    try {
      const data = await invoke<RideData>('load_ride_data', { filePath: path, maxPoints: 1000 });
      rideData = data;
      loadingRide = false;
      await renderCharts(data);
    } catch (err: any) {
      errorMsg = typeof err === 'string' ? err : (err?.message || 'Nie udało się wczytać pliku przejazdu');
      rideData = null;
      loadingRide = false;
    }
  }

  async function refreshRides(autoSelectFirst = true) {
    loadingList = true;
    errorMsg = null;
    try {
      const list = await invoke<RideSummary[]>('list_rides');
      rides = list ?? [];
      if (rides.length === 0) {
        selectedPath = null;
        rideData = null;
      } else if (autoSelectFirst && (!selectedPath || !rides.some((r) => r.file_path === selectedPath))) {
        await selectRide(rides[0].file_path);
      }
    } catch (err: any) {
      errorMsg = typeof err === 'string' ? err : (err?.message || 'Nie udało się pobrać listy przejazdów');
      rides = [];
    } finally {
      loadingList = false;
    }
  }

  async function handlePickFolder() {
    if (isPickingDir || $recordingStatus.recording) return;
    isPickingDir = true;
    try {
      const st = await invoke<RecordingStatus | null>('pick_recording_dir');
      if (st) {
        recordingStatus.set(st);
        selectedPath = null;
        await refreshRides(true);
      }
    } catch (err: any) {
      errorMsg = typeof err === 'string' ? err : (err?.message || 'Błąd wyboru folderu');
    } finally {
      isPickingDir = false;
    }
  }

  async function handleOpenFolder() {
    try {
      await invoke('open_recording_dir');
    } catch (err: any) {
      errorMsg = typeof err === 'string' ? err : (err?.message || 'Nie udało się otworzyć folderu');
    }
  }

  async function handleDeleteRide(path: string) {
    try {
      await invoke('delete_ride', { filePath: path });
      confirmDeletePath = null;
      if (selectedPath === path) {
        selectedPath = null;
        rideData = null;
      }
      await refreshRides(true);
    } catch (err: any) {
      errorMsg = typeof err === 'string' ? err : (err?.message || 'Nie udało się usunąć przejazdu');
    }
  }

  let prevSaveDir = '';
  let prevRecording = false;

  $effect(() => {
    const dir = $recordingStatus.save_dir;
    const rec = $recordingStatus.recording;
    if (prevSaveDir && dir && dir !== prevSaveDir) {
      selectedPath = null;
      refreshRides(true);
    }
    if (prevRecording && !rec) {
      refreshRides(true);
    }
    prevSaveDir = dir;
    prevRecording = rec;
  });

  onMount(() => {
    prevSaveDir = $recordingStatus.save_dir;
    prevRecording = $recordingStatus.recording;
    refreshRides(true);

    return () => {
      renderToken++;
      [voltChart, currChart, powerChart, h2Chart, tempChart, driveChart].forEach((el) => {
        if (el) {
          try {
            Plotly.purge(el);
          } catch {}
        }
      });
    };
  });
</script>

<div class="rides-header-card">
  <div class="rides-header-left">
    <h2 class="rides-title">Historia przejazdów (CSV)</h2>
    <span class="rides-folder-pill" title={$recordingStatus.save_dir || 'Documents/engine-diag'}>
      📁 {$recordingStatus.save_dir || 'Documents/engine-diag'}
    </span>
  </div>
  <div class="rides-header-actions">
    <button
      type="button"
      class="btn-secondary"
      disabled={isPickingDir || $recordingStatus.recording}
      onclick={handlePickFolder}
    >
      {isPickingDir ? 'Wybieranie...' : 'Zmień folder'}
    </button>
    <button type="button" class="btn-secondary" onclick={handleOpenFolder}>
      Otwórz folder
    </button>
    <button type="button" class="btn-primary" disabled={loadingList} onclick={() => refreshRides(true)}>
      {loadingList ? 'Ładowanie...' : 'Odśwież'}
    </button>
  </div>
</div>

{#if errorMsg}
  <div class="error-banner">{errorMsg}</div>
{/if}

<div class="rides-layout">
  <section class="rides-list-panel" aria-label="Lista zapisanych przejazdów">
    <div class="panel-header">
      <span>Ostatnie przejazdy ({rides.length})</span>
    </div>

    {#if loadingList && rides.length === 0}
      <div class="empty-state">Wczytywanie listy plików CSV...</div>
    {:else if rides.length === 0}
      <div class="empty-state">
        <div class="empty-title">Brak zapisanych przejazdów</div>
        <div class="empty-desc">
          Włącz przełącznik <strong>Zapis do CSV</strong> w panelu bocznym podczas jazdy, aby zapisać dane telemetryczne, lub wybierz inny folder z plikami <code>.csv</code>.
        </div>
      </div>
    {:else}
      <div class="rides-list">
        {#each rides as ride (ride.file_path)}
          <div
            class="ride-item"
            class:selected={selectedPath === ride.file_path}
            role="button"
            tabindex="0"
            onclick={() => selectRide(ride.file_path)}
            onkeydown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                selectRide(ride.file_path);
              }
            }}
          >
            <div class="ride-item-top">
              <span class="ride-filename" title={ride.filename}>{ride.filename}</span>
              <span class="source-pill {ride.source === 'can' ? 'can' : 'grafana'}">
                {ride.source.toUpperCase()}
              </span>
            </div>
            <div class="ride-item-meta">
              <span>{formatRideDate(ride.started_at_iso)}</span>
              <span>{formatDuration(ride.duration_ms)}</span>
            </div>
            <div class="ride-item-sub">
              <span>{ride.sample_count.toLocaleString('pl-PL')} próbek · {formatFileSize(ride.file_size_bytes)}</span>
              <span>P_max: {fmtVal(ride.max_power_fc, 0)} W</span>
            </div>

            {#if confirmDeletePath === ride.file_path}
              <!-- svelte-ignore a11y_no_static_element_interactions -->
              <div class="delete-confirm" onclick={(e) => e.stopPropagation()} onkeydown={(e) => e.stopPropagation()}>
                <span>Usunąć plik?</span>
                <button type="button" class="btn-del-yes" onclick={() => handleDeleteRide(ride.file_path)}>Tak</button>
                <button type="button" class="btn-del-no" onclick={() => (confirmDeletePath = null)}>Nie</button>
              </div>
            {:else}
              <button
                type="button"
                class="btn-delete-ride"
                title="Usuń przejazd"
                aria-label="Usuń przejazd {ride.filename}"
                onclick={(e) => {
                  e.stopPropagation();
                  confirmDeletePath = ride.file_path;
                }}
              >
                ✕
              </button>
            {/if}
          </div>
        {/each}
      </div>
    {/if}
  </section>

  <section class="ride-details-panel">
    {#if loadingRide}
      <div class="empty-state detail-empty">Wczytywanie wykresów przejazdu...</div>
    {:else if !rideData}
      <div class="empty-state detail-empty">
        <div class="empty-title">Wybierz przejazd z listy</div>
        <div class="empty-desc">Po wybraniu pliku CSV zobaczysz podsumowanie parametrów oraz interaktywne wykresy z całego przejazdu.</div>
      </div>
    {:else}
      <div class="kpi-grid">
        <div class="kpi-card">
          <span class="kpi-label">Czas trwania</span>
          <span class="kpi-val">{formatDuration(rideData.stats.duration_ms)}</span>
          <span class="kpi-sub">{rideData.stats.total_samples.toLocaleString('pl-PL')} próbek</span>
        </div>
        <div class="kpi-card">
          <span class="kpi-label">Moc P_FC</span>
          <span class="kpi-val">{fmtVal(rideData.stats.max_p_fc, 0)} <span class="kpi-unit">W</span></span>
          <span class="kpi-sub">śr. {fmtVal(rideData.stats.avg_p_fc, 0)} W</span>
        </div>
        <div class="kpi-card">
          <span class="kpi-label">Napięcie U_FC</span>
          <span class="kpi-val">{fmtVal(rideData.stats.avg_u_fc, 1)} <span class="kpi-unit">V</span></span>
          <span class="kpi-sub">maks. {fmtVal(rideData.stats.max_u_fc, 1)} V</span>
        </div>
        <div class="kpi-card">
          <span class="kpi-label">Prąd I_FC</span>
          <span class="kpi-val">{fmtVal(rideData.stats.max_i_fc, 1)} <span class="kpi-unit">A</span></span>
          <span class="kpi-sub">śr. {fmtVal(rideData.stats.avg_i_fc, 1)} A</span>
        </div>
        <div class="kpi-card">
          <span class="kpi-label">Temperatura</span>
          <span class="kpi-val">{fmtVal(rideData.stats.max_temp, 1)} <span class="kpi-unit">°C</span></span>
          <span class="kpi-sub">śr. {fmtVal(rideData.stats.avg_temp, 1)} °C</span>
        </div>
        <div class="kpi-card">
          <span class="kpi-label">Napęd</span>
          <span class="kpi-val">{fmtVal(rideData.stats.max_rpm, 0)} <span class="kpi-unit">RPM</span></span>
          <span class="kpi-sub">
            {rideData.stats.max_speed > 0 ? `maks. ${fmtVal(rideData.stats.max_speed, 1)} km/h` : `źródło: ${rideData.source.toUpperCase()}`}
          </span>
        </div>
        {#if hasH2Data(rideData)}
          <div class="kpi-card">
            <span class="kpi-label">Przepływ H₂</span>
            <span class="kpi-val">{fmtVal(rideData.stats.max_h2_flow, 2)} <span class="kpi-unit">Ln/min</span></span>
            <span class="kpi-sub">śr. {fmtVal(rideData.stats.avg_h2_flow, 2)} Ln/min</span>
          </div>
        {/if}
      </div>

      <div class="ride-charts-stack">
        <div class="chart-container">
          <h3 class="chart-title">Napięcia (U_FC, U_SC, U_MC)</h3>
          <div class="canvas-wrapper"><div class="plotly-chart" bind:this={voltChart}></div></div>
        </div>

        <div class="chart-container">
          <h3 class="chart-title">Prądy (I_FC, I_SC, I_MC)</h3>
          <div class="canvas-wrapper"><div class="plotly-chart" bind:this={currChart}></div></div>
        </div>

        <div class="chart-container">
          <h3 class="chart-title">Moc (P_FC, P_SC, P_MC)</h3>
          <div class="canvas-wrapper"><div class="plotly-chart" bind:this={powerChart}></div></div>
        </div>

        {#if hasH2Data(rideData)}
          <div class="chart-container">
            <h3 class="chart-title">Wodór — przepływ H₂ i ciśnienie LP</h3>
            <div class="canvas-wrapper"><div class="plotly-chart" bind:this={h2Chart}></div></div>
          </div>
        {/if}

        <div class="chart-container">
          <h3 class="chart-title">Temperatura</h3>
          <div class="canvas-wrapper"><div class="plotly-chart" bind:this={tempChart}></div></div>
        </div>

        <div class="chart-container">
          <h3 class="chart-title">Prędkość obrotowa (RPM){rideData.stats.max_speed > 0 ? ' i prędkość pojazdu (km/h)' : ''}</h3>
          <div class="canvas-wrapper"><div class="plotly-chart" bind:this={driveChart}></div></div>
        </div>
      </div>
    {/if}
  </section>
</div>

<style>
  .rides-header-card {
    background-color: #18181b;
    border: 1px solid #27272a;
    border-radius: 12px;
    padding: 14px 18px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    flex-wrap: wrap;
  }

  .rides-header-left {
    display: flex;
    align-items: center;
    gap: 12px;
    flex-wrap: wrap;
    min-width: 0;
  }

  .rides-title {
    margin: 0;
    font-size: 1rem;
    font-weight: 600;
    color: #f4f4f5;
  }

  .rides-folder-pill {
    font-size: 0.76rem;
    color: #a1a1aa;
    background-color: #09090b;
    border: 1px solid #27272a;
    border-radius: 9999px;
    padding: 4px 10px;
    font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
    max-width: 420px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .rides-header-actions {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-shrink: 0;
  }

  .btn-primary,
  .btn-secondary {
    padding: 6px 12px;
    border-radius: 6px;
    font-size: 0.8rem;
    font-weight: 600;
    cursor: pointer;
    transition: all 0.15s ease;
  }

  .btn-primary {
    background: linear-gradient(135deg, #2563eb, #1d4ed8);
    border: 1px solid #3b82f6;
    color: #ffffff;
  }

  .btn-primary:hover:not(:disabled) {
    background: linear-gradient(135deg, #3b82f6, #2563eb);
  }

  .btn-secondary {
    background-color: #27272a;
    border: 1px solid #3f3f46;
    color: #d4d4d8;
  }

  .btn-secondary:hover:not(:disabled) {
    background-color: #3f3f46;
    color: #ffffff;
  }

  .btn-primary:disabled,
  .btn-secondary:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .error-banner {
    background-color: rgba(239, 68, 68, 0.12);
    border: 1px solid rgba(239, 68, 68, 0.35);
    color: #fca5a5;
    padding: 10px 14px;
    border-radius: 8px;
    font-size: 0.82rem;
  }

  .rides-layout {
    display: grid;
    grid-template-columns: 300px 1fr;
    gap: 16px;
    align-items: start;
  }

  @media (max-width: 1050px) {
    .rides-layout {
      grid-template-columns: 1fr;
    }
  }

  .rides-list-panel {
    background-color: #18181b;
    border: 1px solid #27272a;
    border-radius: 12px;
    padding: 12px;
    display: flex;
    flex-direction: column;
    gap: 10px;
    max-height: calc(100vh - 140px);
    overflow-y: auto;
  }

  .panel-header {
    font-size: 0.78rem;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: #a1a1aa;
    padding-bottom: 6px;
    border-bottom: 1px solid #27272a;
  }

  .rides-list {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .ride-item {
    position: relative;
    background-color: #121215;
    border: 1px solid #27272a;
    border-radius: 8px;
    padding: 10px 28px 10px 12px;
    cursor: pointer;
    transition: border-color 0.15s ease, background-color 0.15s ease;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .ride-item:hover {
    border-color: #3f3f46;
    background-color: #1c1c21;
  }

  .ride-item.selected {
    border-color: #3b82f6;
    background-color: rgba(59, 130, 246, 0.1);
  }

  .ride-item-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
  }

  .ride-filename {
    font-size: 0.82rem;
    font-weight: 600;
    color: #f4f4f5;
    font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .source-pill {
    font-size: 0.65rem;
    font-weight: 700;
    padding: 2px 6px;
    border-radius: 4px;
    flex-shrink: 0;
  }

  .source-pill.can {
    background-color: rgba(59, 130, 246, 0.2);
    color: #93c5fd;
    border: 1px solid rgba(59, 130, 246, 0.4);
  }

  .source-pill.grafana {
    background-color: rgba(16, 185, 129, 0.2);
    color: #6ee7b7;
    border: 1px solid rgba(16, 185, 129, 0.4);
  }

  .ride-item-meta,
  .ride-item-sub {
    display: flex;
    justify-content: space-between;
    font-size: 0.72rem;
    color: #a1a1aa;
  }

  .ride-item-sub {
    color: #71717a;
    font-size: 0.7rem;
  }

  .btn-delete-ride {
    position: absolute;
    top: 8px;
    right: 6px;
    background: transparent;
    border: none;
    color: #71717a;
    cursor: pointer;
    font-size: 0.78rem;
    padding: 2px 5px;
    border-radius: 4px;
  }

  .btn-delete-ride:hover {
    color: #f87171;
    background-color: rgba(239, 68, 68, 0.15);
  }

  .delete-confirm {
    margin-top: 6px;
    padding-top: 6px;
    border-top: 1px solid #27272a;
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 0.72rem;
    color: #fca5a5;
  }

  .btn-del-yes,
  .btn-del-no {
    padding: 2px 8px;
    border-radius: 4px;
    font-size: 0.7rem;
    font-weight: 600;
    cursor: pointer;
  }

  .btn-del-yes {
    background-color: #dc2626;
    border: 1px solid #ef4444;
    color: #ffffff;
  }

  .btn-del-no {
    background-color: #27272a;
    border: 1px solid #3f3f46;
    color: #d4d4d8;
  }

  .ride-details-panel {
    display: flex;
    flex-direction: column;
    gap: 16px;
    min-width: 0;
  }

  .kpi-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(145px, 1fr));
    gap: 10px;
  }

  .kpi-card {
    background-color: #18181b;
    border: 1px solid #27272a;
    border-radius: 10px;
    padding: 10px 14px;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .kpi-label {
    font-size: 0.72rem;
    color: #71717a;
    text-transform: uppercase;
    letter-spacing: 0.04em;
  }

  .kpi-val {
    font-size: 1.15rem;
    font-weight: 700;
    color: #ffffff;
  }

  .kpi-unit {
    font-size: 0.75rem;
    font-weight: 400;
    color: #a1a1aa;
  }

  .kpi-sub {
    font-size: 0.72rem;
    color: #a1a1aa;
  }

  .ride-charts-stack {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  .chart-container {
    background-color: #18181b;
    border: 1px solid #27272a;
    border-radius: 12px;
    padding: 16px 20px;
  }

  .chart-title {
    font-size: 0.9rem;
    color: #a1a1aa;
    margin: 0 0 10px 0;
  }

  .canvas-wrapper {
    height: 240px;
    width: 100%;
  }

  .plotly-chart {
    width: 100%;
    height: 100%;
  }

  .empty-state {
    padding: 24px 16px;
    text-align: center;
    color: #71717a;
    font-size: 0.84rem;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .detail-empty {
    background-color: #18181b;
    border: 1px solid #27272a;
    border-radius: 12px;
    padding: 48px 24px;
  }

  .empty-title {
    font-size: 0.95rem;
    font-weight: 600;
    color: #d4d4d8;
  }

  .empty-desc {
    font-size: 0.8rem;
    color: #a1a1aa;
    line-height: 1.45;
  }
</style>
