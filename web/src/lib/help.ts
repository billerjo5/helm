export interface HelpTopicDefinition {
  tool: 'ffmpeg' | 'handbrake';
  topic: string;
  label: string;
  requiresTarget?: boolean;
}

export const HELP_TOPICS: HelpTopicDefinition[] = [
  { tool: 'ffmpeg', topic: 'version', label: 'FFmpeg Version' },
  { tool: 'ffmpeg', topic: 'help', label: 'FFmpeg Help' },
  { tool: 'ffmpeg', topic: 'encoders', label: 'Video & Audio Encoders' },
  { tool: 'ffmpeg', topic: 'decoders', label: 'Decoders' },
  { tool: 'ffmpeg', topic: 'hwaccels', label: 'Hardware Accels' },
  { tool: 'ffmpeg', topic: 'formats', label: 'Formats' },
  { tool: 'ffmpeg', topic: 'filters', label: 'Filters' },
  { tool: 'ffmpeg', topic: 'encoder_detail', label: 'Inspect Encoder', requiresTarget: true },
  { tool: 'ffmpeg', topic: 'decoder_detail', label: 'Inspect Decoder', requiresTarget: true },
  { tool: 'handbrake', topic: 'version', label: 'HandBrake Version' },
  { tool: 'handbrake', topic: 'help', label: 'HandBrake Help' },
  { tool: 'handbrake', topic: 'presets', label: 'HandBrake Presets' },
];

export function validateHelpTarget(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return 'Enter a codec name (e.g. hevc_nvenc, libx265, h264_qsv).';
  if (trimmed.length > 48 || !/^[A-Za-z0-9_]+$/.test(trimmed)) {
    return 'Codec name may only contain ASCII letters, digits, and underscores (max 48 chars).';
  }
  return null;
}

export const PAGE_HINTS: Record<string, { title: string; tips: string[] }> = {
  dashboard: {
    title: 'Dashboard Workspace',
    tips: [
      'Click Edit Workspace to create multiple named dashboards, add charts from the widget gallery, resize cards and save atomically for all users.',
      'Admins can lock shared layouts with the Admin-only switch and mute offline nodes without changing aggregate totals.',
    ],
  },
  files: {
    title: 'Queues & Files',
    tips: [
      'Use filter chips to narrow by codec, container, resolution, audio language or health status before queuing bulk actions.',
      'Staged transcodes stay isolated until you explicitly approve or reject them.',
    ],
  },
  libraries: {
    title: 'Libraries',
    tips: [
      'Keep Staging Mode enabled on new libraries so you can verify output quality and size delta before replacing originals.',
      'Set per-library priority (-1000 to +1000) and weekly active hours to control when media is processed.',
    ],
  },
  flows: {
    title: 'Flow Studio',
    tips: [
      'Use the dry-run Flow Simulator against an existing media file before assigning a Flow to a production library.',
      'Install any built-in starter template as a baseline and customize codec/audio/subtitle branches safely.',
    ],
  },
  automations: {
    title: 'Automations',
    tips: [
      'Combine scheduled cron triggers with filtered file selections for maintenance runs without altering default library rules.',
    ],
  },
  nodes: {
    title: 'Worker Nodes',
    tips: [
      'Generate a single-use enrollment token to join a remote Linux or Windows `helm node` agent over WebSocket + HTTP Relay.',
      'Use node schedules and CPU/GPU slot caps to avoid saturating shared media hosts during prime hours.',
    ],
  },
  plugins: {
    title: 'Plugins',
    tips: [
      'Test plugins against a sample file before wiring them into a Flow.',
    ],
  },
  integrations: {
    title: 'Integrations',
    tips: [
      'Connect Plex, Jellyfin, Emby, Sonarr, Radarr or webhooks to trigger targeted library refreshes after published swaps.',
    ],
  },
  reports: {
    title: 'Jobs & Execution Reports',
    tips: [
      'Search across archived job logs, download complete or anonymized reports, and copy stable #job/<id> links.',
      'Bulk delete old logs while keeping statistical history, or check "Also remove statistical contribution" to clear test runs.',
    ],
  },
  analytics: {
    title: 'Analytics & Annual Recap',
    tips: [
      'Compare rolling performance windows in Job Performance, inspect target codec conversion and queue ETAs in Inventory & Matrix, or browse calendar-year recaps.',
    ],
  },
  settings: {
    title: 'System & Preferences',
    tips: [
      'Switch interface language (9 locales), toast position and theme here, or run safe FFmpeg/HandBrakeCLI help queries from the Help Center.',
    ],
  },
};

export interface SetupGuideStep {
  id: string;
  title: string;
  detail: string;
  done: boolean;
  actionTab: string;
  actionLabel: string;
}

export function computeSetupSteps(state: {
  hasFfmpeg: boolean;
  librariesCount: number;
  totalFiles: number;
  totalJobs: number;
}): SetupGuideStep[] {
  return [
    {
      id: 'verify-tools',
      title: '1. Verify FFmpeg & hardware encoders',
      detail: state.hasFfmpeg
        ? 'FFmpeg is detected and ready on this host.'
        : 'Install FFmpeg (and optional HandBrakeCLI / GPU drivers) and check System -> Host Media Diagnostics.',
      done: state.hasFfmpeg,
      actionTab: 'settings',
      actionLabel: 'Inspect Host Diagnostics',
    },
    {
      id: 'add-library',
      title: '2. Create your first media library',
      detail:
        state.librariesCount > 0
          ? `${state.librariesCount} library configured.`
          : 'Point Helm at a media folder with Staging Mode enabled so originals stay untouched until reviewed.',
      done: state.librariesCount > 0,
      actionTab: 'libraries',
      actionLabel: 'Configure Libraries',
    },
    {
      id: 'scan-files',
      title: '3. Run an initial library scan',
      detail:
        state.totalFiles > 0
          ? `${state.totalFiles.toLocaleString()} media file(s) indexed.`
          : 'Trigger a scan on your library to probe codecs, streams, durations and bitrates.',
      done: state.totalFiles > 0,
      actionTab: 'files',
      actionLabel: 'Browse Queues & Files',
    },
    {
      id: 'first-job',
      title: '4. Complete a health check or test transcode',
      detail:
        state.totalJobs > 0
          ? `${state.totalJobs.toLocaleString()} job(s) recorded.`
          : 'Unpause a library or queue a single file for a health check or staged transcode.',
      done: state.totalJobs > 0,
      actionTab: 'reports',
      actionLabel: 'Open Jobs & Logs',
    },
    {
      id: 'review-analytics',
      title: '5. Customize dashboards & review analytics',
      detail: 'Pin resource history, target codec progress and queue ETA widgets to a shared dashboard.',
      done: state.totalJobs > 0 && state.totalFiles > 0,
      actionTab: 'analytics',
      actionLabel: 'Explore Analytics',
    },
  ];
}

export const UNRAID_NVIDIA_GUIDE = [
  {
    step: 'Install the NVIDIA Driver plugin',
    detail: 'In Unraid Community Applications, install "Nvidia Driver" by ich777 and reboot if prompted. Confirm your GPU appears under Settings -> Nvidia Driver.',
  },
  {
    step: 'Pass the NVIDIA runtime to the Helm container',
    detail: 'Edit the Helm Docker template, switch to Advanced View, and add Extra Parameters: --runtime=nvidia',
  },
  {
    step: 'Configure GPU visibility environment variables',
    detail: 'Add container variables NVIDIA_VISIBLE_DEVICES=all (or a specific GPU UUID) and NVIDIA_DRIVER_CAPABILITIES=all.',
  },
  {
    step: 'Verify NVENC inside Helm',
    detail: 'Start the container, open Help Console -> FFmpeg Hardware Accels (or System -> Host Media Diagnostics), and confirm h264_nvenc / hevc_nvenc / av1_nvenc appear under Verified Hardware Encoders.',
  },
];

export const UNRAID_INTEL_QSV_GUIDE = [
  {
    step: 'Load the Intel i915 kernel module on boot',
    detail: 'Install the "Intel GPU TOP" plugin from Community Applications (or add `modprobe i915` to /boot/config/go) so /dev/dri is created automatically.',
  },
  {
    step: 'Pass /dev/dri into the Helm container',
    detail: 'Edit the Helm Docker template -> Add another Path, Port, Variable, Label or Device -> Config Type: Device -> Value: /dev/dri (or Extra Parameters: --device=/dev/dri).',
  },
  {
    step: 'Confirm render group permissions',
    detail: 'Ensure the container user has access to /dev/dri/renderD128 (standard Unraid root or matching render GID).',
  },
  {
    step: 'Verify Quick Sync / VA-API inside Helm',
    detail: 'Open Help Console -> FFmpeg Hardware Accels and confirm qsv / vaapi plus hevc_qsv or hevc_vaapi appear under Verified Hardware Encoders.',
  },
];
