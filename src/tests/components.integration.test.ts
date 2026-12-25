import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/svelte';
import { createRawSnippet } from 'svelte';
type EventHandler = (event: { payload: unknown }) => void;

const { listeners, invokeMock, pageStore } = vi.hoisted(() => {
  type PageVal = { url: URL };
  let currentPage: PageVal = { url: new URL('http://localhost/') };
  const pageSubs = new Set<(val: PageVal) => void>();

  return {
    listeners: {} as Record<string, EventHandler[]>,
    invokeMock: vi.fn(),
    pageStore: {
      subscribe(fn: (val: PageVal) => void) {
        fn(currentPage);
        pageSubs.add(fn);
        return () => pageSubs.delete(fn);
      },
      set(val: PageVal) {
        currentPage = val;
        for (const fn of pageSubs) fn(currentPage);
      },
    },
  };
});

vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, cb: EventHandler) => {
    if (!listeners[name]) listeners[name] = [];
    listeners[name].push(cb);
    return () => {
      listeners[name] = (listeners[name] || []).filter((fn) => fn !== cb);
    };
  }),
}));

vi.mock('$app/stores', () => ({
  page: pageStore,
}));

vi.mock('plotly.js-dist-min', () => ({
  default: {
    newPlot: vi.fn(),
    extendTraces: vi.fn(),
    update: vi.fn(),
    relayout: vi.fn(),
  },
}));

function emitTauriEvent(name: string, payload: unknown) {
  for (const cb of listeners[name] ?? []) {
    cb({ payload });
  }
}

import Plotly from 'plotly.js-dist-min';
import GrafanaPage from '../routes/grafana/+page.svelte';
import CanPage from '../routes/can/+page.svelte';
import RidesPage from '../routes/rides/+page.svelte';
import RootLayout from '../routes/+layout.svelte';
import { canConnected, canConnectionInfo, dbStatus, recordingStatus } from '$lib/stores';

describe('Svelte component integration tests', () => {
  beforeEach(() => {
    for (const k of Object.keys(listeners)) delete listeners[k];
    invokeMock.mockReset();
    vi.mocked(Plotly.newPlot).mockClear();
    localStorage.clear();
    canConnected.set(false);
    canConnectionInfo.set({
      connected: false,
      channel: null,
      channel_label: 'Rozłączono',
      baudrate_label: '500 kbit/s',
      manual_disconnected: false,
    });
    dbStatus.set({ connected: false, message: 'Rozłączono' });
    recordingStatus.set({
      recording: false,
      save_dir: 'C:\\Users\\Test\\Documents\\engine-diag',
      current_file: null,
      current_filename: null,
      source: null,
      sample_count: 0,
      started_at_ms: null,
    });
    pageStore.set({ url: new URL('http://localhost/') });
  });

  describe('Grafana view (+page.svelte)', () => {
    it('disables charts when DB is disconnected while keeping credentials form enabled and never writes password to localStorage', async () => {
      invokeMock.mockImplementation(async (cmd: string) => {
        if (cmd === 'get_db_config') {
          return {
            host: 'localhost',
            port: 5432,
            user: 'postgres',
            dbname: 'engine_db',
            tls_mode: 'auto',
            has_password: true,
          };
        }
        if (cmd === 'get_db_status') {
          return { connected: false, message: 'Brak połączenia' };
        }
        if (cmd === 'save_db_config') {
          return 'Dane zapisane pomyślnie';
        }
        return null;
      });

      const { container } = render(GrafanaPage);

      await waitFor(() => {
        const wrapper = container.querySelector('.charts-area-wrapper');
        expect(wrapper?.classList.contains('disabled')).toBe(true);
      });

      expect(screen.getByText('Brak aktywnego połączenia z bazą danych (PostgreSQL)')).toBeTruthy();

      // Credentials inputs must stay editable even when charts are disabled
      const hostInput = screen.getByLabelText('Host') as HTMLInputElement;
      expect(hostInput.disabled).toBe(false);
      await fireEvent.input(hostInput, { target: { value: '192.168.1.50' } });

      const submitBtn = screen.getByRole('button', { name: /Zastosuj i połącz z bazą/i });
      expect((submitBtn as HTMLButtonElement).disabled).toBe(false);
      await fireEvent.click(submitBtn);

      await waitFor(() => {
        expect(invokeMock).toHaveBeenCalledWith('save_db_config', {
          config: expect.objectContaining({
            host: '192.168.1.50',
            tls_mode: 'auto',
            password: null,
            clear_password: false,
          }),
        });
      });

      // Plaintext config/password must never be saved to localStorage
      expect(localStorage.getItem('engine_db_config')).toBeNull();

      // When DB connects via event, charts unlock and Disconnect button appears
      emitTauriEvent('db-connection-status', { connected: true, message: 'Połączono (TLS: engine_db @ 192.168.1.50:5432)' });
      await waitFor(() => {
        const wrapper = container.querySelector('.charts-area-wrapper');
        expect(wrapper?.classList.contains('disabled')).toBe(false);
      });

      const disconnectBtn = screen.getByRole('button', { name: 'Rozłącz' });
      await fireEvent.click(disconnectBtn);
      await waitFor(() => {
        expect(invokeMock).toHaveBeenCalledWith('disconnect_db');
      });
    });

    it('migrates and removes legacy plaintext engine_db_config from localStorage on mount', async () => {
      localStorage.setItem(
        'engine_db_config',
        JSON.stringify({
          host: '10.0.0.15',
          port: 5433,
          user: 'legacy_user',
          password: 'legacy_plaintext_pw',
          dbname: 'legacy_db',
        })
      );

      invokeMock.mockImplementation(async (cmd: string) => {
        if (cmd === 'migrate_legacy_db_config') return true;
        if (cmd === 'get_db_config') {
          return {
            host: '10.0.0.15',
            port: 5433,
            user: 'legacy_user',
            dbname: 'legacy_db',
            tls_mode: 'auto',
            has_password: true,
          };
        }
        if (cmd === 'get_db_status') {
          return { connected: false, message: 'Brak połączenia' };
        }
        return null;
      });

      render(GrafanaPage);

      await waitFor(() => {
        expect(invokeMock).toHaveBeenCalledWith('migrate_legacy_db_config', {
          legacy: expect.objectContaining({
            host: '10.0.0.15',
            port: 5433,
            user: 'legacy_user',
            password: 'legacy_plaintext_pw',
            dbname: 'legacy_db',
          }),
        });
      });

      await waitFor(() => {
        expect(localStorage.getItem('engine_db_config')).toBeNull();
      });
    });
  });

  describe('CAN view (/can/+page.svelte)', () => {
    it('disables entire CAN page when USB is disconnected and enables on hotplug event', async () => {
      invokeMock.mockImplementation(async (cmd: string) => {
        if (cmd === 'get_can_status') return false;
        return null;
      });

      const { container } = render(CanPage);

      await waitFor(() => {
        expect(container.querySelector('.can-view-wrapper')?.classList.contains('disabled')).toBe(true);
      });
      expect(screen.getByText('Nasłuchiwanie USB w toku...')).toBeTruthy();

      // Simulate USB hotplug detection
      emitTauriEvent('can-connection-status', true);
      await waitFor(() => {
        expect(container.querySelector('.can-view-wrapper')?.classList.contains('disabled')).toBe(false);
      });

      // Simulate cable unplug -> immediately disabled again
      emitTauriEvent('can-connection-status', false);
      await waitFor(() => {
        expect(container.querySelector('.can-view-wrapper')?.classList.contains('disabled')).toBe(true);
      });
    });

    it('disables PID gain inputs unless fanMode is set to Regulator PID (2)', async () => {
      invokeMock.mockResolvedValue(true);
      render(CanPage);

      const pInput = screen.getByLabelText('Wzmocnienie P') as HTMLInputElement;
      const iInput = screen.getByLabelText('Wzmocnienie I') as HTMLInputElement;
      const dInput = screen.getByLabelText('Wzmocnienie D') as HTMLInputElement;
      const modeSelect = screen.getByLabelText('Tryb wentylatora') as HTMLSelectElement;

      // Default mode 0 (Manual) -> PID disabled
      expect(pInput.disabled).toBe(true);
      expect(iInput.disabled).toBe(true);
      expect(dInput.disabled).toBe(true);

      // Switch to mode 2 (Regulator PID) -> PID enabled
      await fireEvent.change(modeSelect, { target: { value: '2' } });
      await waitFor(() => {
        expect(pInput.disabled).toBe(false);
        expect(iInput.disabled).toBe(false);
        expect(dInput.disabled).toBe(false);
      });

      // Switch to mode 1 (Linear) -> PID disabled again
      await fireEvent.change(modeSelect, { target: { value: '1' } });
      await waitFor(() => {
        expect(pInput.disabled).toBe(true);
      });
    });

    it('locks FCCU action button while waiting for CAN bus confirmation frame', async () => {
      invokeMock.mockImplementation(async (cmd: string) => {
        if (cmd === 'get_can_status') return true;
        if (cmd === 'send_fccu_command') return 'FCCU_MAIN_VALVE_COMMAND → ON';
        return null;
      });

      render(CanPage);

      const openValveBtn = screen.getByRole('button', { name: 'Otwórz zawór główny' }) as HTMLButtonElement;
      await fireEvent.click(openValveBtn);

      // Button becomes disabled waiting for CAN telemetry confirmation
      await waitFor(() => {
        expect(openValveBtn.disabled).toBe(true);
        expect(openValveBtn.textContent).toContain('Otwieranie...');
      });

      // Simulate receiving CAN telemetry confirming valve opened
      emitTauriEvent('can-data-update', {
        fccu_state: 2,
        fccu_main_valve: true,
        fccu_purge_valve: false,
        fccu_fan_state: false,
        fccu_fan_duty: 0,
        fccu_version: 'v1.2.3',
        fc_output_voltage: 48.5,
        fc_output_current: 10.2,
      });

      await waitFor(() => {
        const closeValveBtn = screen.getByRole('button', { name: 'Zamknij zawór główny' }) as HTMLButtonElement;
        expect(closeValveBtn.disabled).toBe(false);
      });
    });

    it('renders H2 flowmeter chart stats and extended DBC telemetry on CAN updates', async () => {
      invokeMock.mockImplementation(async (cmd: string) => {
        if (cmd === 'get_can_status') return true;
        return null;
      });

      const { container, getByTestId } = render(CanPage);

      await waitFor(() => {
        expect(container.querySelector('.can-view-wrapper')?.classList.contains('disabled')).toBe(false);
      });

      emitTauriEvent('can-data-update', {
        fccu_state: 2,
        fccu_main_valve: true,
        fccu_purge_valve: false,
        fccu_fan_state: true,
        fccu_fan_duty: 50,
        fccu_version: 'v2.4.15',
        fccu_build_id: 4660,
        fc_output_voltage: 48.0,
        fc_output_current: 10.0,
        h2_flow: 14.75,
        h2_total_volume: 123.45,
        h2_lp_pressure: 1.85,
        h2_hp_pressure: 290.5,
        fccu_leakage_voltage: 0.42,
        fc_temp: 54.2,
        ambient_temp: 23.1,
        ambient_humidity: 45.6,
        ambient_pressure: 500.2,
        fccu_dcdc_voltage: 24.1,
        fccu_dcdc_current: 3.5,
        fccu_load_current: 9.8,
        fccu_ho_current_1: 1.2,
        fccu_ho_current_2: 2.3,
        fccu_ho_current_3: 3.4,
        speed: 38.5,
        rpm: 2100,
        mcu_active_faults: ['ERROR_FC_V_LOW'],
      });

      await waitFor(() => {
        const flowCard = getByTestId('flowmeter-chart-card');
        expect(flowCard.textContent).toContain('14,75 Ln/min');
        expect(flowCard.textContent).toContain('123,45 Ln');

        const envCard = getByTestId('dbc-hydrogen-env-card');
        expect(envCard.textContent).toContain('1,85 bar');
        expect(envCard.textContent).toContain('290,5 bar');
        expect(envCard.textContent).toContain('54,2 °C');

        const diagCard = getByTestId('dbc-drive-diag-card');
        expect(diagCard.textContent).toContain('38,5 km/h');
        expect(diagCard.textContent).toContain('ERROR_FC_V_LOW');
      });
    });

    it('displays active PCAN channel info and triggers disconnect_pcan on Rozłącz click', async () => {
      invokeMock.mockImplementation(async (cmd: string) => {
        if (cmd === 'get_can_status') return true;
        if (cmd === 'get_can_connection_info') {
          return {
            connected: true,
            channel: 0x51,
            channel_label: 'PCAN_USBBUS1 (0x51)',
            baudrate_label: '500 kbit/s',
            manual_disconnected: false,
          };
        }
        if (cmd === 'disconnect_pcan') return 'Rozłączono adapter PCAN-USB';
        return null;
      });

      const { getByTestId } = render(CanPage);

      await waitFor(() => {
        const bar = getByTestId('can-connection-bar');
        expect(bar.textContent).toContain('PCAN_USBBUS1 (0x51)');
      });

      const disconnectBtn = screen.getByRole('button', { name: 'Rozłącz' });
      await fireEvent.click(disconnectBtn);

      await waitFor(() => {
        expect(invokeMock).toHaveBeenCalledWith('disconnect_pcan');
      });
    });
  });

  describe('Root Layout sidebar (+layout.svelte)', () => {
    const emptyChildren = createRawSnippet(() => ({
      render: () => '<div data-testid="slot-content"></div>',
    }));

    it('disables U_SC, U_MC, I_SC, I_MC, P_SC, P_MC on /can and disables all cards on disconnect', async () => {
      pageStore.set({ url: new URL('http://localhost/can') });
      invokeMock.mockImplementation(async (cmd: string) => {
        if (cmd === 'get_can_status') return true;
        if (cmd === 'get_db_status') return { connected: false, message: 'Rozłączono' };
        return null;
      });

      const { container } = render(RootLayout, { props: { children: emptyChildren } });

      await waitFor(() => {
        expect(screen.getByText('Połączono')).toBeTruthy();
      });

      // On /can, U_FC is active while U_SC and U_MC are always disabled
      const cards = Array.from(container.querySelectorAll('.metric-card'));
      const cardByLabel = (lbl: string) =>
        cards.find((el) => el.querySelector('.metric-label')?.textContent === lbl);

      expect(cardByLabel('U_FC')?.classList.contains('disabled')).toBe(false);
      expect(cardByLabel('U_SC')?.classList.contains('disabled')).toBe(true);
      expect(cardByLabel('U_MC')?.classList.contains('disabled')).toBe(true);
      expect(cardByLabel('I_SC')?.classList.contains('disabled')).toBe(true);
      expect(cardByLabel('P_MC')?.classList.contains('disabled')).toBe(true);

      // Simulate USB disconnect -> even U_FC turns disabled and status becomes Rozłączono
      emitTauriEvent('can-connection-status', false);
      await waitFor(() => {
        expect(cardByLabel('U_FC')?.classList.contains('disabled')).toBe(true);
        expect(screen.getByText('Rozłączono')).toBeTruthy();
      });
    });

    it('toggles CSV recording on/off and updates save path via folder picker', async () => {
      pageStore.set({ url: new URL('http://localhost/can') });
      invokeMock.mockImplementation(async (cmd: string) => {
        if (cmd === 'get_can_status') return true;
        if (cmd === 'get_db_status') return { connected: false, message: 'Rozłączono' };
        if (cmd === 'get_recording_status') {
          return {
            recording: false,
            save_dir: 'C:\\Users\\Test\\Documents\\engine-diag',
            current_file: null,
            current_filename: null,
            source: null,
            sample_count: 0,
            started_at_ms: null,
          };
        }
        if (cmd === 'start_recording') {
          return {
            recording: true,
            save_dir: 'C:\\Users\\Test\\Documents\\engine-diag',
            current_file: 'C:\\Users\\Test\\Documents\\engine-diag\\2026-12-15-v1.csv',
            current_filename: '2026-12-15-v1.csv',
            source: 'can',
            sample_count: 10,
            started_at_ms: Date.now(),
          };
        }
        if (cmd === 'stop_recording') {
          return {
            recording: false,
            save_dir: 'C:\\Users\\Test\\Documents\\engine-diag',
            current_file: null,
            current_filename: null,
            source: null,
            sample_count: 0,
            started_at_ms: null,
          };
        }
        if (cmd === 'pick_recording_dir') {
          return {
            recording: false,
            save_dir: 'D:\\telemetry-logs',
            current_file: null,
            current_filename: null,
            source: null,
            sample_count: 0,
            started_at_ms: null,
          };
        }
        return null;
      });

      const { getByTestId } = render(RootLayout, { props: { children: emptyChildren } });

      const toggle = getByTestId('csv-record-toggle');
      expect(toggle.getAttribute('aria-checked')).toBe('false');

      await fireEvent.click(toggle);
      await waitFor(() => {
        expect(invokeMock).toHaveBeenCalledWith('start_recording', { source: 'can' });
        expect(toggle.getAttribute('aria-checked')).toBe('true');
        expect(screen.getByText('2026-12-15-v1.csv')).toBeTruthy();
      });

      await fireEvent.click(toggle);
      await waitFor(() => {
        expect(invokeMock).toHaveBeenCalledWith('stop_recording');
        expect(toggle.getAttribute('aria-checked')).toBe('false');
      });

      const pickBtn = screen.getByRole('button', { name: 'Zmień folder' });
      await fireEvent.click(pickBtn);
      await waitFor(() => {
        expect(invokeMock).toHaveBeenCalledWith('pick_recording_dir');
        expect(screen.getByText('D:\\telemetry-logs')).toBeTruthy();
      });
    });
  });

  describe('Rides history view (/rides/+page.svelte)', () => {
    it('loads recent rides list and renders summary KPIs for selected ride', async () => {
      invokeMock.mockImplementation(async (cmd: string) => {
        if (cmd === 'list_rides') {
          return [
            {
              filename: '2026-12-15-v2.csv',
              file_path: 'C:\\Users\\Test\\Documents\\engine-diag\\2026-12-15-v2.csv',
              source: 'can',
              started_at_iso: '2026-12-15T14:30:00.000',
              started_at_ms: 1797345000000,
              duration_ms: 125000,
              sample_count: 2500,
              file_size_bytes: 245760,
              max_power_fc: 620,
              avg_power_fc: 410,
              max_rpm: 3400,
              max_speed: 44.5,
              max_temp: 58.2,
            },
          ];
        }
        if (cmd === 'load_ride_data') {
          return {
            filename: '2026-12-15-v2.csv',
            file_path: 'C:\\Users\\Test\\Documents\\engine-diag\\2026-12-15-v2.csv',
            source: 'can',
            stats: {
              duration_ms: 125000,
              total_samples: 2500,
              returned_samples: 2,
              avg_u_fc: 47.5,
              max_u_fc: 49.0,
              avg_i_fc: 8.6,
              max_i_fc: 13.0,
              avg_p_fc: 410,
              max_p_fc: 620,
              max_temp: 58.2,
              avg_temp: 51.0,
              max_rpm: 3400,
              max_speed: 44.5,
              avg_h2_flow: 7.4,
              max_h2_flow: 11.2,
              max_h2_total_volume: 140,
              max_energy_wh: 55,
            },
            points: [
              {
                t_ms: 1797345000000,
                t_iso: '2026-12-15T14:30:00.000',
                u_fc: 49.0,
                u_sc: 28.0,
                u_mc: 30.0,
                i_fc: 8.0,
                i_sc: 2.0,
                i_mc: 6.0,
                p_fc: 392,
                p_sc: 56,
                p_mc: 180,
                temperature: 50.0,
                rpm: 2800,
                speed: 35.0,
                h2_flow: 7.0,
                h2_total_volume: 100,
                h2_lp_pressure: 1.5,
                h2_hp_pressure: 280,
                energy_wh: 40,
              },
              {
                t_ms: 1797345125000,
                t_iso: '2026-12-15T14:32:05.000',
                u_fc: 46.0,
                u_sc: 27.5,
                u_mc: 29.5,
                i_fc: 13.0,
                i_sc: 3.0,
                i_mc: 9.0,
                p_fc: 620,
                p_sc: 82.5,
                p_mc: 265.5,
                temperature: 58.2,
                rpm: 3400,
                speed: 44.5,
                h2_flow: 11.2,
                h2_total_volume: 140,
                h2_lp_pressure: 1.48,
                h2_hp_pressure: 275,
                energy_wh: 55,
              },
            ],
          };
        }
        return null;
      });

      render(RidesPage);

      await waitFor(() => {
        expect(screen.getByText('2026-12-15-v2.csv')).toBeTruthy();
        expect(screen.getAllByText('02:05').length).toBeGreaterThanOrEqual(2);
        expect(screen.getByText(/maks\. 44,5 km\/h/)).toBeTruthy();
      });

      expect(invokeMock).toHaveBeenCalledWith('list_rides');
      expect(invokeMock).toHaveBeenCalledWith('load_ride_data', {
        filePath: 'C:\\Users\\Test\\Documents\\engine-diag\\2026-12-15-v2.csv',
        maxPoints: 1000,
      });
      await waitFor(() => {
        expect(Plotly.newPlot).toHaveBeenCalledTimes(6);
      });
    });
  });
});
