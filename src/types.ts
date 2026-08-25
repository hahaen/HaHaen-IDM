export type TaskStatus =
  | "waiting"
  | "downloading"
  | "paused"
  | "completed"
  | "failed"
  | "cancelled"
  | "merging"
  | "verifying";

export interface SegmentState {
  index: number;
  start: number;
  end: number;
  downloaded: number;
  completed: boolean;
  status: "waiting" | "downloading" | "paused" | "completed" | "cancelled" | "failed";
}

export interface DownloadTask {
  id: string;
  url: string;
  file_name: string;
  save_dir: string;
  temp_dir: string;
  status: TaskStatus;
  total_bytes: number | null;
  downloaded_bytes: number;
  speed_bps: number;
  eta_seconds: number | null;
  connections: number;
  connection_mode: "auto" | "manual" | null;
  supports_range: boolean | null;
  etag: string | null;
  last_modified: string | null;
  error: string | null;
  created_at: string;
  updated_at: string;
  segments: SegmentState[];
}

export interface UrlInfo {
  file_name: string;
  total_bytes: number | null;
  supports_range: boolean;
  etag: string | null;
  last_modified: string | null;
}

export interface Settings {
  default_download_dir: string;
  default_connections: number;
  max_active_tasks: number;
  auto_start: boolean;
  auto_verify: boolean;
  open_folder_after_download: boolean;
  send_notification: boolean;
  speed_limit_bps: number | null;
  timeout_seconds: number;
  retry_count: number;
  retry_interval_seconds: number;
  theme: "light" | "dark" | "system";
}
