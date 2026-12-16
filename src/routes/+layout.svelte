<script lang="ts">
  import { onMount } from 'svelte';
  import { get } from 'svelte/store';
  import { page } from '$app/stores';
  import { listen } from '@tauri-apps/api/event';
  import { invoke } from '@tauri-apps/api/core';
  import { currentReadings, canConnected, canConnectionInfo, lastCanFrameTime, dbStatus, recordingStatus, emptyEngineData } from '$lib/stores';
  import { fmtVal, getStatus } from '$lib/chartUtils';
  import { checkForAppUpdate, type Update } from '$lib/updater';
  import UpdateBanner from '$lib/components/UpdateBanner.svelte';
  import type { EngineData, CanReadData, CanConnectionInfo, DbStatus, RecordingStatus } from '$lib/types';

  let { children } = $props();
  let availableUpdate = $state<Update | null>(null);
  let updateDismissed = $state(false);

  let isCanTab = $derived($page.url.pathname === '/can');
  let isRidesTab = $derived($page.url.pathname === '/rides');
  let isGrafanaTab = $derived(!isCanTab && !isRidesTab);
  let isCurrentSourceConnected = $derived(
    isCanTab ? $canConnected : $dbStatus.connected
  );

  // CSV Recording UI state
  let isTogglingRec = $state(false);
  let isPickingDir = $state(false);
  let isEditingDir = $state(false);
  let dirInputValue = $state('');
  let recFeedback = $state<{ type: 'ok' | 'err'; text: string } | null>(null);
  let recElapsedSec = $state(0);
  let recSampleCount = $state(0);
  let recPollTimer: ReturnType<typeof setInterval> | null = null;
  let recPollInFlight = false;

  function stopRecTimer() {
    if (recPollTimer !== null) {
      clearInterval(recPollTimer);
      recPollTimer = null;
    }
    recPollInFlight = false;
  }

  function startRecTimer(startedAtMs: number | null) {
    stopRecTimer();
    const origin = startedAtMs ?? Date.now();
    recElapsedSec = Math.max(0, Math.floor((Date.now() - origin) / 1000));
    recPollTimer = setInterval(() => {
      const current = get(recordingStatus);
      if (!current.recording) {
        stopRecTimer();
        recElapsedSec = 0;
        return;
      }
      recElapsedSec = Math.max(0, Math.floor((Date.now() - (current.started_at_ms ?? origin)) / 1000));
      if (!recPollInFlight) {
        recPollInFlight = true;
        invoke<number>('get_recording_sample_count')
          .then((count) => {
            if (typeof count === 'number') recSampleCount = count;
          })
          .catch(() => {})
          .finally(() => {
            recPollInFlight = false;
          });
      }
    }, 1000);
  }

  function showRecFeedback(type: 'ok' | 'err', text: string) {
    recFeedback = { type, text };
    setTimeout(() => {
      if (recFeedback?.text === text) recFeedback = null;
    }, 3500);
  }

  function formatElapsed(sec: number): string {
    const m = Math.floor(sec / 60);
    const s = sec % 60;
    return `${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`;
  }

  async function handleToggleRecording() {
    if (isTogglingRec) return;
    isTogglingRec = true;
    try {
      const current = get(recordingStatus);
      if (current.recording) {
        const prevFile = current.current_filename;
        stopRecTimer();
        const st = await invoke<RecordingStatus>('stop_recording');
        if (st) recordingStatus.set(st);
        recElapsedSec = 0;
        recSampleCount = 0;
        showRecFeedback('ok', prevFile ? `Zapisano z bufora: ${prevFile}` : 'Zapisano bufor do CSV');
      } else {
        const source: 'can' | 'grafana' = isRidesTab
          ? (get(canConnected) ? 'can' : 'grafana')
          : (isCanTab ? 'can' : 'grafana');
        const st = await invoke<RecordingStatus>('start_recording', { source });
        if (st) {
          recordingStatus.set(st);
          recSampleCount = st.sample_count ?? 0;
          if (st.recording) startRecTimer(st.started_at_ms);
        }
        showRecFeedback('ok', `Buforowanie → ${st?.current_filename ?? 'CSV'}`);
      }
    } catch (err: any) {
      showRecFeedback('err', typeof err === 'string' ? err : (err?.message || 'Błąd zapisu CSV'));
    } finally {
      isTogglingRec = false;
    }
  }

  async function handlePickRecordingDir() {
    if (isPickingDir || get(recordingStatus).recording) return;
    isPickingDir = true;
    try {
      const st = await invoke<RecordingStatus | null>('pick_recording_dir');
      if (st) {
        recordingStatus.set(st);
        showRecFeedback('ok', 'Zmieniono folder zapisu');
      }
    } catch (err: any) {
      showRecFeedback('err', typeof err === 'string' ? err : (err?.message || 'Błąd wyboru folderu'));
    } finally {
      isPickingDir = false;
    }
  }

  function startEditDir() {
    const current = get(recordingStatus);
    if (current.recording) return;
    dirInputValue = current.save_dir;
    isEditingDir = true;
  }

  async function saveEditedDir() {
    const trimmed = dirInputValue.trim();
    if (!trimmed) {
      showRecFeedback('err', 'Ścieżka nie może być pusta');
      return;
    }
    try {
      const st = await invoke<RecordingStatus>('set_recording_dir', { path: trimmed });
      if (st) recordingStatus.set(st);
      isEditingDir = false;
      showRecFeedback('ok', 'Zapisano ścieżkę');
    } catch (err: any) {
      showRecFeedback('err', typeof err === 'string' ? err : (err?.message || 'Nieprawidłowa ścieżka'));
    }
  }

  async function handleOpenRecordingDir() {
    try {
      await invoke('open_recording_dir');
    } catch (err: any) {
      showRecFeedback('err', typeof err === 'string' ? err : (err?.message || 'Nie udało się otworzyć folderu'));
    }
  }

  const thresholds = {
    voltage: { min: 40, max: 52 },
    current: { min: 0, max: 15 },
    temperature: { min: 0, max: 75 },
    rpm: { min: 0, max: 6500 },
    power: { min: 0, max: 1000 }
  };

  interface MetricCardDef {
    label: string;
    key: keyof EngineData;
    unit: string;
    decimals: number;
    threshold: keyof typeof thresholds;
    canActive: boolean;
  }

  const metricGroups: MetricCardDef[][] = [
    [
      { label: 'U_FC', key: 'voltage1', unit: 'V', decimals: 1, threshold: 'voltage', canActive: true },
      { label: 'U_SC', key: 'voltage2', unit: 'V', decimals: 1, threshold: 'voltage', canActive: false },
      { label: 'U_MC', key: 'voltage3', unit: 'V', decimals: 1, threshold: 'voltage', canActive: false }
    ],
    [
      { label: 'I_FC', key: 'current1', unit: 'A', decimals: 1, threshold: 'current', canActive: true },
      { label: 'I_SC', key: 'current2', unit: 'A', decimals: 1, threshold: 'current', canActive: false },
      { label: 'I_MC', key: 'current3', unit: 'A', decimals: 1, threshold: 'current', canActive: false }
    ],
    [
      { label: 'P_FC', key: 'power1', unit: 'W', decimals: 0, threshold: 'power', canActive: true },
      { label: 'P_SC', key: 'power2', unit: 'W', decimals: 0, threshold: 'power', canActive: false },
      { label: 'P_MC', key: 'power3', unit: 'W', decimals: 0, threshold: 'power', canActive: false }
    ]
  ];

  const standaloneMetrics: MetricCardDef[] = [
    { label: 'Temperatura', key: 'temperature', unit: '°C', decimals: 1, threshold: 'temperature', canActive: true },
    { label: 'Prędkość obrotowa', key: 'rpm', unit: 'obr./min', decimals: 0, threshold: 'rpm', canActive: true }
  ];

  function resetCanReadings() {
    lastCanFrameTime.set('—');
    if (isCanTab) {
      currentReadings.set(emptyEngineData());
    }
  }

  function applyCanStatus(connected: boolean) {
    canConnected.set(connected);
    if (!connected) {
      resetCanReadings();
    }
  }

  function applyCanInfo(info: CanConnectionInfo) {
    if (!info) return;
    canConnectionInfo.set(info);
    applyCanStatus(info.connected);
  }

  async function handleSidebarCanToggle() {
    if ($canConnected) {
      await invoke('disconnect_pcan').catch(() => {});
      applyCanStatus(false);
    } else {
      await invoke('reconnect_pcan').catch(() => {});
    }
  }

  async function handleSidebarDbToggle() {
    if ($dbStatus.connected) {
      await invoke('disconnect_db').catch(() => {});
      dbStatus.set({ connected: false, message: 'Rozłączono ręcznie' });
    } else {
      await invoke('reconnect_db').catch(() => {});
    }
  }

  onMount(() => {
    invoke<boolean>('get_can_status')
      .then(applyCanStatus)
      .catch(() => {});

    invoke<CanConnectionInfo>('get_can_connection_info')
      .then((info) => {
        if (info) applyCanInfo(info);
      })
      .catch(() => {});

    invoke<DbStatus>('get_db_status')
      .then((status) => {
        if (status) dbStatus.set(status);
      })
      .catch(() => {});

    invoke<RecordingStatus>('get_recording_status')
      .then((status) => {
        if (status) {
          recordingStatus.set(status);
          recSampleCount = status.sample_count ?? 0;
          if (status.recording) startRecTimer(status.started_at_ms);
        }
      })
      .catch(() => {});

    checkForAppUpdate()
      .then((upd) => {
        if (upd) {
          availableUpdate = upd;
        }
      })
      .catch(() => {});

    const unlistenCanStatus = listen<boolean>('can-connection-status', (event) => applyCanStatus(event.payload));
    const unlistenCanInfo = listen<CanConnectionInfo>('can-connection-info', (event) => applyCanInfo(event.payload));

    const unlistenPg = listen<EngineData>('engine-data-update', (event) => {
      if (!isCanTab) {
        currentReadings.set(event.payload);
      }
    });

    let lastSidebarCanUpdateMs = 0;
    const SIDEBAR_CAN_THROTTLE_MS = 100;

    const unlistenCan = listen<CanReadData>('can-data-update', (event) => {
      if (!get(canConnected)) return;
      const now = Date.now();
      if (now - lastSidebarCanUpdateMs < SIDEBAR_CAN_THROTTLE_MS) return;
      lastSidebarCanUpdateMs = now;

      const d = event.payload;
      lastCanFrameTime.set(new Date(now).toLocaleTimeString());

      if (isCanTab) {
        currentReadings.set({
          voltage1: d.fc_output_voltage ?? 0,
          voltage2: d.sc_voltage ?? 0,
          voltage3: d.mc_supply_voltage ?? 0,
          current1: d.fc_output_current ?? 0,
          current2: d.sc_current ?? 0,
          current3: d.mc_supply_current ?? 0,
          power1: d.fc_w ?? 0,
          power2: (d.sc_voltage ?? 0) * (d.sc_current ?? 0),
          power3: (d.mc_supply_voltage ?? 0) * (d.mc_supply_current ?? 0),
          temperature: d.fc_temp ?? 0,
          rpm: d.rpm ?? 0
        });
      }
    });

    const unlistenDb = listen<DbStatus>('db-connection-status', (event) => {
      dbStatus.set(event.payload);
    });

    const unlisteners = [unlistenPg, unlistenCan, unlistenDb, unlistenCanStatus, unlistenCanInfo];
    return () => {
      stopRecTimer();
      unlisteners.forEach((p) => p.then((u) => u()));
    };
  });
</script>

<div class="dashboard">
  <aside class="sidebar">
    <h1 class="logo">Monitor magistrali CAN</h1>

    <div class="section">
      <h2 class="section-title">Widok / Źródło danych</h2>
      <div class="source-buttons">
        <a href="/" class="source-btn {isGrafanaTab ? 'active' : ''}">
          Grafana
        </a>
        <a href="/can" class="source-btn {isCanTab ? 'active' : ''}">
          CAN
        </a>
        <a href="/rides" class="source-btn {isRidesTab ? 'active' : ''}">
          Przejazdy (CSV)
        </a>
      </div>
    </div>

    <div class="section" data-testid="csv-recording-section">
      <h2 class="section-title">Zapis do CSV</h2>
      <div class="rec-box" class:is-recording={$recordingStatus.recording}>
        <div class="rec-toggle-row">
          <div class="rec-toggle-info">
            <span class="rec-dot" class:active={$recordingStatus.recording}></span>
            <span class="rec-label">
              {$recordingStatus.recording ? 'Buforowanie (RAM)' : 'Zapis wyłączony'}
            </span>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={$recordingStatus.recording}
            aria-label="Przełącz zapis danych do pliku CSV"
            class="rec-switch"
            class:on={$recordingStatus.recording}
            disabled={isTogglingRec}
            onclick={handleToggleRecording}
            data-testid="csv-record-toggle"
          >
            <span class="rec-switch-thumb"></span>
          </button>
        </div>

        {#if $recordingStatus.recording}
          <div class="rec-live-meta">
            <span class="rec-file-name" title={$recordingStatus.current_file ?? ''}>
              {$recordingStatus.current_filename}
            </span>
            <span class="rec-live-stats">
              {formatElapsed(recElapsedSec)} · w buforze: {recSampleCount} · {($recordingStatus.source ?? '').toUpperCase()}
            </span>
          </div>
        {/if}

        <div class="rec-path-block">
          <span class="rec-path-label">Folder zapisu</span>
          {#if isEditingDir}
            <div class="rec-path-edit">
              <input
                type="text"
                class="rec-path-input"
                bind:value={dirInputValue}
                placeholder="Ścieżka do folderu..."
                aria-label="Ścieżka folderu zapisu CSV"
                onkeydown={(e) => {
                  if (e.key === 'Enter') saveEditedDir();
                  if (e.key === 'Escape') isEditingDir = false;
                }}
              />
              <div class="rec-path-edit-btns">
                <button type="button" class="rec-mini-btn primary" onclick={saveEditedDir}>Zapisz</button>
                <button type="button" class="rec-mini-btn" onclick={() => (isEditingDir = false)}>Anuluj</button>
              </div>
            </div>
          {:else}
            <div class="rec-path-value" title={$recordingStatus.save_dir || 'Documents/engine-diag'}>
              {$recordingStatus.save_dir || 'Documents/engine-diag'}
            </div>
            <div class="rec-path-actions">
              <button
                type="button"
                class="rec-mini-btn"
                disabled={isPickingDir || $recordingStatus.recording}
                onclick={handlePickRecordingDir}
                title="Wybierz folder w oknie systemowym"
              >
                {isPickingDir ? 'Wybieranie...' : 'Zmień folder'}
              </button>
              <button
                type="button"
                class="rec-mini-btn"
                disabled={$recordingStatus.recording}
                onclick={startEditDir}
                title="Wpisz ścieżkę ręcznie"
              >
                Edytuj
              </button>
              <button
                type="button"
                class="rec-mini-btn"
                onclick={handleOpenRecordingDir}
                title="Otwórz folder w eksploratorze plików"
              >
                Otwórz
              </button>
            </div>
          {/if}
        </div>

        {#if recFeedback}
          <div class="rec-feedback {recFeedback.type === 'err' ? 'err' : 'ok'}">
            {recFeedback.text}
          </div>
        {/if}
      </div>
    </div>

    <div class="section">
      <h2 class="section-title">Pomiary na żywo</h2>

      {#snippet metricCard(m: MetricCardDef)}
        {@const disabled = (!m.canActive && isCanTab) || !isCurrentSourceConnected}
        {@const val = $currentReadings[m.key]}
        <div
          class="metric-card status-{disabled ? 'disabled' : getStatus(val, thresholds[m.threshold])}"
          class:disabled
        >
          <div class="metric-header"><span class="metric-label">{m.label}</span><div class="indicator"></div></div>
          <div class="metric-value">{disabled ? '—' : fmtVal(val, m.decimals)} <span class="unit">{m.unit}</span></div>
        </div>
      {/snippet}

      {#each metricGroups as group}
        <div class="metric-group">
          {#each group as m}
            {@render metricCard(m)}
          {/each}
        </div>
      {/each}

      {#each standaloneMetrics as m}
        {@render metricCard(m)}
      {/each}
    </div>

    <div class="section can-comm-section">
      <h2 class="section-title">{isCanTab ? 'Komunikacja CAN' : 'Baza danych'}</h2>
      <div class="can-comm-box">
        {#if isCanTab}
          <div class="can-comm-row">
            <span class="can-comm-label">Połączenie</span>
            <span class="can-comm-value {$canConnected ? 'status-text-ok' : 'status-text-err'}">
              {$canConnected ? 'Połączono' : 'Rozłączono'}
            </span>
          </div>
          <div class="can-comm-row">
            <span class="can-comm-label">Port / Kanał</span>
            <span class="can-comm-value can-comm-desc" title={$canConnectionInfo.channel_label}>
              {$canConnected ? $canConnectionInfo.channel_label : '—'}
            </span>
          </div>
          <div class="can-comm-row">
            <span class="can-comm-label">Ostatnia ramka</span>
            <span class="can-comm-value">{$canConnected ? $lastCanFrameTime : '—'}</span>
          </div>
          <button
            type="button"
            class="sidebar-conn-btn {$canConnected ? 'disconnect' : 'connect'}"
            onclick={handleSidebarCanToggle}
          >
            {$canConnected ? 'Rozłącz CAN' : 'Połącz CAN'}
          </button>
        {:else}
          <div class="can-comm-row">
            <span class="can-comm-label">Połączenie</span>
            <span class="can-comm-value {$dbStatus.connected ? 'status-text-ok' : 'status-text-err'}">
              {$dbStatus.connected ? 'Połączono' : 'Rozłączono'}
            </span>
          </div>
          <div class="can-comm-row">
            <span class="can-comm-label">Status</span>
            <span class="can-comm-value can-comm-desc" title={$dbStatus.message}>
              {$dbStatus.message}
            </span>
          </div>
          <button
            type="button"
            class="sidebar-conn-btn {$dbStatus.connected ? 'disconnect' : 'connect'}"
            onclick={handleSidebarDbToggle}
          >
            {$dbStatus.connected ? 'Rozłącz bazę' : 'Połącz z bazą'}
          </button>
        {/if}
      </div>
    </div>
  </aside>

  <main class="charts-area">
    {#if availableUpdate && !updateDismissed}
      <UpdateBanner update={availableUpdate} onDismiss={() => (updateDismissed = true)} />
    {/if}
    {@render children()}
  </main>
</div>

<style>
  :global(body) {
    margin: 0;
    padding: 0;
    background-color: #09090b;
    color: #e4e4e7;
    font-family: 'Segoe UI', system-ui, sans-serif;
    height: 100vh;
    overflow: hidden;
  }

  .dashboard {
    display: flex;
    height: 100vh;
    width: 100vw;
  }

  .sidebar {
    width: 260px;
    background-color: #121215;
    border-right: 1px solid #27272a;
    display: flex;
    flex-direction: column;
    padding: 20px 16px;
    gap: 20px;
    overflow-y: auto;
    flex-shrink: 0;
  }

  .logo {
    font-size: 1.1rem;
    font-weight: 700;
    color: #ffffff;
    margin: 0;
    padding-bottom: 12px;
    border-bottom: 1px solid #27272a;
  }

  .section {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .section-title {
    font-size: 0.72rem;
    text-transform: uppercase;
    letter-spacing: 0.05em;
    color: #71717a;
    font-weight: 600;
    margin: 0;
  }

  .source-buttons {
    display: flex;
    flex-direction: column;
    gap: 8px;
    background-color: #18181b;
    padding: 4px;
    border-radius: 8px;
    border: 1px solid #27272a;
  }

  .source-btn {
    flex: 1;
    padding: 8px 12px;
    border-radius: 6px;
    border: none;
    background: transparent;
    color: #a1a1aa;
    font-size: 0.85rem;
    font-weight: 500;
    cursor: pointer;
    transition: all 0.2s;
    text-align: center;
    text-decoration: none;
    display: block;
  }

  .source-btn:hover {
    color: #ffffff;
  }

  .source-btn.active {
    background-color: #3b82f6;
    color: #ffffff;
    font-weight: 600;
  }

  .metric-group {
    display: flex;
    gap: 8px;
  }

  .metric-group :global(.metric-card) {
    flex: 1;
    min-width: 0;
    padding: 8px 10px;
  }

  .metric-group :global(.metric-label) {
    font-size: 0.7rem;
  }

  .metric-group :global(.metric-value) {
    font-size: 0.95rem;
  }

  .metric-card {
    background-color: #18181b;
    border: 1px solid #27272a;
    border-radius: 8px;
    padding: 10px 14px;
    display: flex;
    flex-direction: column;
    gap: 4px;
    transition: opacity 0.25s ease, background-color 0.25s ease, border-color 0.25s ease;
  }

  .metric-card.disabled {
    opacity: 0.38;
    background-color: #121214;
    border-color: #202023;
    cursor: not-allowed;
    user-select: none;
  }

  .metric-card.disabled .metric-label {
    color: #52525b;
  }

  .metric-card.disabled .metric-value {
    color: #52525b;
  }

  .metric-card.disabled .indicator {
    background-color: #3f3f46 !important;
  }

  .metric-header {
    display: flex;
    justify-content: space-between;
    align-items: center;
  }

  .metric-label {
    font-size: 0.75rem;
    color: #a1a1aa;
  }

  .metric-value {
    font-size: 1.15rem;
    font-weight: 600;
    color: #ffffff;
  }

  .unit {
    font-size: 0.75rem;
    color: #71717a;
    font-weight: 400;
  }

  .indicator {
    width: 6px;
    height: 6px;
    border-radius: 50%;
  }

  .status-normal .indicator { background-color: #22c55e; }
  .status-warning .indicator { background-color: #f59e0b; }
  .status-alarm .indicator { background-color: #ef4444; }

  .can-comm-section {
    margin-top: auto;
  }

  .can-comm-box {
    background-color: #18181b;
    border: 1px solid #27272a;
    border-radius: 8px;
    padding: 10px 12px;
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: 0.75rem;
  }

  .can-comm-row {
    display: flex;
    justify-content: space-between;
    color: #a1a1aa;
  }

  .can-comm-value {
    color: #ffffff;
    font-weight: 500;
  }

  .status-text-ok {
    color: #4ade80 !important;
  }

  .status-text-err {
    color: #f87171 !important;
  }

  .can-comm-desc {
    max-width: 140px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    text-align: right;
  }

  .sidebar-conn-btn {
    margin-top: 4px;
    width: 100%;
    padding: 6px 10px;
    border-radius: 6px;
    font-size: 0.75rem;
    font-weight: 600;
    cursor: pointer;
    transition: all 0.15s ease;
  }

  .sidebar-conn-btn.disconnect {
    background: rgba(239, 68, 68, 0.14);
    border: 1px solid rgba(239, 68, 68, 0.45);
    color: #fca5a5;
  }

  .sidebar-conn-btn.disconnect:hover {
    background: rgba(239, 68, 68, 0.25);
    color: #ffffff;
    border-color: #ef4444;
  }

  .sidebar-conn-btn.connect {
    background: rgba(59, 130, 246, 0.18);
    border: 1px solid rgba(59, 130, 246, 0.5);
    color: #93c5fd;
  }

  .sidebar-conn-btn.connect:hover {
    background: rgba(59, 130, 246, 0.32);
    color: #ffffff;
    border-color: #3b82f6;
  }

  .charts-area {
    flex: 1;
    padding: 20px;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 16px;
  }

  .rec-box {
    background-color: #18181b;
    border: 1px solid #27272a;
    border-radius: 8px;
    padding: 10px 12px;
    display: flex;
    flex-direction: column;
    gap: 8px;
    transition: border-color 0.2s ease, background-color 0.2s ease;
  }

  .rec-box.is-recording {
    border-color: rgba(239, 68, 68, 0.55);
    background-color: rgba(239, 68, 68, 0.06);
  }

  .rec-toggle-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }

  .rec-toggle-info {
    display: flex;
    align-items: center;
    gap: 7px;
  }

  .rec-dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background-color: #52525b;
    flex-shrink: 0;
  }

  .rec-dot.active {
    background-color: #ef4444;
    box-shadow: 0 0 6px rgba(239, 68, 68, 0.75);
  }

  .rec-label {
    font-size: 0.8rem;
    font-weight: 600;
    color: #e4e4e7;
  }

  .rec-switch {
    position: relative;
    width: 40px;
    height: 22px;
    border-radius: 9999px;
    border: 1px solid #3f3f46;
    background-color: #27272a;
    cursor: pointer;
    padding: 0;
    transition: background-color 0.2s ease, border-color 0.2s ease;
    flex-shrink: 0;
  }

  .rec-switch.on {
    background-color: #ef4444;
    border-color: #f87171;
  }

  .rec-switch:disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }

  .rec-switch-thumb {
    position: absolute;
    top: 2px;
    left: 2px;
    width: 16px;
    height: 16px;
    border-radius: 50%;
    background-color: #ffffff;
    transition: transform 0.2s ease;
  }

  .rec-switch.on .rec-switch-thumb {
    transform: translateX(18px);
  }

  .rec-live-meta {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 6px 8px;
    border-radius: 6px;
    background-color: rgba(9, 9, 11, 0.65);
    border: 1px solid rgba(239, 68, 68, 0.25);
  }

  .rec-file-name {
    font-size: 0.74rem;
    font-weight: 600;
    color: #fca5a5;
    font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .rec-live-stats {
    font-size: 0.7rem;
    color: #a1a1aa;
  }

  .rec-path-block {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding-top: 4px;
    border-top: 1px solid #27272a;
  }

  .rec-path-label {
    font-size: 0.68rem;
    color: #71717a;
    text-transform: uppercase;
    letter-spacing: 0.04em;
  }

  .rec-path-value {
    font-size: 0.72rem;
    color: #d4d4d8;
    font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    background-color: #09090b;
    border: 1px solid #27272a;
    border-radius: 5px;
    padding: 4px 6px;
  }

  .rec-path-actions {
    display: flex;
    gap: 4px;
    flex-wrap: wrap;
  }

  .rec-path-edit {
    display: flex;
    flex-direction: column;
    gap: 5px;
  }

  .rec-path-input {
    width: 100%;
    box-sizing: border-box;
    background-color: #09090b;
    border: 1px solid #3b82f6;
    border-radius: 5px;
    padding: 5px 7px;
    color: #f4f4f5;
    font-size: 0.72rem;
    font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
    outline: none;
  }

  .rec-path-edit-btns {
    display: flex;
    gap: 4px;
  }

  .rec-mini-btn {
    flex: 1;
    padding: 4px 6px;
    border-radius: 5px;
    border: 1px solid #3f3f46;
    background-color: #27272a;
    color: #d4d4d8;
    font-size: 0.68rem;
    font-weight: 500;
    cursor: pointer;
    transition: all 0.15s ease;
    white-space: nowrap;
  }

  .rec-mini-btn:hover:not(:disabled) {
    background-color: #3f3f46;
    color: #ffffff;
  }

  .rec-mini-btn.primary {
    background-color: #2563eb;
    border-color: #3b82f6;
    color: #ffffff;
  }

  .rec-mini-btn.primary:hover:not(:disabled) {
    background-color: #3b82f6;
  }

  .rec-mini-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .rec-feedback {
    font-size: 0.7rem;
    padding: 4px 6px;
    border-radius: 5px;
    word-break: break-word;
  }

  .rec-feedback.ok {
    background-color: rgba(34, 197, 94, 0.12);
    color: #4ade80;
    border: 1px solid rgba(34, 197, 94, 0.25);
  }

  .rec-feedback.err {
    background-color: rgba(239, 68, 68, 0.12);
    color: #f87171;
    border: 1px solid rgba(239, 68, 68, 0.25);
  }
</style>
