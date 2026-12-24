import { invoke } from "@tauri-apps/api/core";
import { translate as t } from "../../i18n";


export type ConfigTool = "codex" | "claude" | "pi" | "antigravity";
export type ConfigMode = "simple" | "advanced";
export type SessionLaunchConfig = { source: "local_default" } | { source: "saved"; config_id: string; revision: number; name: string };
export type SessionConfigFileState = "unchanged" | "changed" | "unavailable";
export type SessionConfigBinding = { source: "launch" } | { source: "external"; switched_after_creation: boolean } | { source: "unavailable" };
export type SimpleModelConfig = { url: string; api_key: string; model: string };
export type ModelConfigSummary = { config_id: string; revision: number; name: string; tool: ConfigTool; model: string | null; mode: ConfigMode };
export type ModelConfigSelection = { config_id: string; revision: number };
export type ModelConfigList = { configs: ModelConfigSummary[] };
export type ModelConfigContent = { config: string; simple: SimpleModelConfig | null };
export type ModelConfigDetail = { summary: ModelConfigSummary; content: ModelConfigContent };
export type ConfigPreview = { tool: ConfigTool; config: string; simple: SimpleModelConfig | null };
export type ConfigSave = { config_id: string; expected_revision: number | null; name: string; mode: ConfigMode; content: ConfigPreview };
export type DiagnosticNetwork = { mode: "direct" } | { mode: "proxy"; url: string };
export type ConnectionDiagnostic = { config_id: string; revision: number; proxy_used: boolean; state: "reachable" | "timeout" | "connection_failed" | "tls_failed" | "request_failed"; http_status: number | null; elapsed_ms: number };
export const diagnoseModelConfig = (summary: ModelConfigSummary, network: DiagnosticNetwork): Promise<ConnectionDiagnostic> => invoke("model_config_diagnose", { request: { config_id: summary.config_id, expected_revision: summary.revision, network } });

export const listModelConfigs = (): Promise<ModelConfigList> => invoke("model_config_list");
export const readModelConfig = (configId: string): Promise<ModelConfigDetail> => invoke("model_config_read", { request: { config_id: configId } });
export const previewModelConfig = (request: ConfigPreview): Promise<ModelConfigContent> => invoke("model_config_preview", { request });
export const saveModelConfig = (request: ConfigSave): Promise<ModelConfigDetail> => invoke("model_config_save", { request });
export const removeModelConfig = (summary: ModelConfigSummary): Promise<ModelConfigList> => invoke("model_config_remove", { request: { config_id: summary.config_id, expected_revision: summary.revision } });
// ADR0395: a pi configuration is one provider object, registered per launch (not a pi file).
export const configFilename = (tool: ConfigTool) => tool === "codex" ? "config.toml" : tool === "pi" ? "pi provider (JSON)" : tool === "antigravity" ? "settings + env (JSON)" : "settings.json";
export const configError = (error: unknown): string => typeof error === "string" ? error : t("无法读取或保存模型配置，请检查本地服务与客户端版本；当前草稿已保留。");
