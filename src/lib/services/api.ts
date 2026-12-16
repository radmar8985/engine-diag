import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type {
  EngineData,
  CanReadData,
  FccuCommandType,
  FccuSettings,
  LightingState,
  RecordingStatus,
  RideSummary,
  RideData,
} from '$lib/types';

/**
 * Sends a single FCCU toggle command to CAN bus via Tauri backend.
 */
export async function sendFccuCommand(
  commandType: FccuCommandType,
  state: boolean
): Promise<string> {
  return await invoke<string>('send_fccu_command', {
    commandType,
    state,
  });
}

/**
 * Sends FCCU fan and purge valve configuration to CAN bus via Tauri backend.
 */
export async function sendFccuSettings(
  settings: FccuSettings
): Promise<string> {
  return await invoke<string>('send_fccu_settings', {
    fanMode: settings.fanMode,
    purgeInterval: settings.purgeInterval,
    pGain: settings.pGain,
    iGain: settings.iGain,
    dGain: settings.dGain,
  });
}

/**
 * Sends lighting commands to vehicle MCU via Tauri backend.
 */
export async function sendLighting(
  lighting: LightingState
): Promise<string> {
  return await invoke<string>('send_lighting', {
    headlight: lighting.headlight,
    positionLight: lighting.positionLight,
    brakeLight: lighting.brakeLight,
    leftIndicator: lighting.leftIndicator,
    rightIndicator: lighting.rightIndicator,
    hazard: lighting.hazard,
  });
}

/**
 * Subscribes to engine data stream from PostgreSQL / TimescaleDB.
 */
export async function subscribeEngineData(
  callback: (data: EngineData) => void
): Promise<UnlistenFn> {
  return await listen<EngineData>('engine-data-update', (event) => {
    callback(event.payload);
  });
}

/**
 * Subscribes to live CAN bus stream.
 */
export async function subscribeCanData(
  callback: (data: CanReadData) => void
): Promise<UnlistenFn> {
  return await listen<CanReadData>('can-data-update', (event) => {
    callback(event.payload);
  });
}

/**
 * Fetches current CSV recording status and save directory from Tauri backend.
 */
export async function getRecordingStatus(): Promise<RecordingStatus> {
  return await invoke<RecordingStatus>('get_recording_status');
}

/**
 * Starts CSV telemetry recording for the given source ('can' | 'grafana').
 */
export async function startRecording(source: 'can' | 'grafana'): Promise<RecordingStatus> {
  return await invoke<RecordingStatus>('start_recording', { source });
}

/**
 * Stops active CSV telemetry recording and flushes the file to disk.
 */
export async function stopRecording(): Promise<RecordingStatus> {
  return await invoke<RecordingStatus>('stop_recording');
}

/**
 * Sets the directory where CSV telemetry recordings are saved and loaded from.
 */
export async function setRecordingDir(path: string): Promise<RecordingStatus> {
  return await invoke<RecordingStatus>('set_recording_dir', { path });
}

/**
 * Opens a native OS folder picker to select the CSV save directory.
 */
export async function pickRecordingDir(): Promise<RecordingStatus | null> {
  return await invoke<RecordingStatus | null>('pick_recording_dir');
}

/**
 * Opens the current CSV save directory in the OS file explorer.
 */
export async function openRecordingDir(): Promise<void> {
  await invoke<void>('open_recording_dir');
}

/**
 * Lists all recorded CSV rides in the configured save directory.
 */
export async function listRides(): Promise<RideSummary[]> {
  return await invoke<RideSummary[]>('list_rides');
}

/**
 * Loads telemetry points and summary statistics for a single CSV ride.
 */
export async function loadRideData(filePath: string, maxPoints = 2500): Promise<RideData> {
  return await invoke<RideData>('load_ride_data', { filePath, maxPoints });
}

/**
 * Deletes a recorded CSV ride file from the configured save directory.
 */
export async function deleteRide(filePath: string): Promise<void> {
  await invoke<void>('delete_ride', { filePath });
}

/**
 * Subscribes to CSV recording status updates from Tauri backend.
 */
export async function subscribeRecordingStatus(
  callback: (status: RecordingStatus) => void
): Promise<UnlistenFn> {
  return await listen<RecordingStatus>('recording-status', (event) => {
    callback(event.payload);
  });
}
