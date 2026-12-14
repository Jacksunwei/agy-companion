export interface DebugConfigStatus {
  enabled: boolean;
  ttl_secs: number;
  config_path: string;
  cache_dir: string;
}

export interface SetDebugConfigArgs {
  enabled: boolean;
  ttl_secs?: number;
}
