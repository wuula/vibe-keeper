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

/** Field hints of the simple form, shared by the computer and the phone (ADR0579). */
export const simpleConfigHints = (tool: ConfigTool) => ({
  urlPlaceholder: tool === "claude" ? "https://api.example.com" : "https://api.example.com/v1",
  url: tool === "codex" ? t("填写支持 Responses API 的服务地址。") : tool === "pi" ? t("填写兼容 OpenAI Chat Completions 的服务地址；其他接口类型请在高级配置中修改 api。") : tool === "antigravity" ? t("填写兼容 Gemini API 的服务地址（官方为 https://generativelanguage.googleapis.com）；需要填写 API Key。") : t("填写兼容 Claude Messages API 的服务地址。"),
  modelPlaceholder: tool === "pi" ? t("必填，服务支持的模型名称") : tool === "antigravity" ? "Gemini 4 Carbon (High)" : t("可留空，使用工具默认模型"),
  model: tool === "pi" ? t("pi 启动时会临时加载这个模型，不修改你的 pi 配置、登录和会话。") : tool === "antigravity" ? t("填写 agy 模型列表（/model）中的名称，例如 Gemini 4 Carbon (High)；agy 不认识的名称会被忽略并使用默认模型，留空同样使用默认模型。启动时 Vibe Keeper 用私有启动脚本临时传入密钥与设置，不修改你的 agy 配置和登录。") : t("留空时不写入 model，由 {tool} 使用默认模型；服务不支持该默认模型时请填写服务支持的模型名称。", { tool: tool === "codex" ? "Codex" : "Claude Code" }),
});

export type ConfigApi = {
  read: (configId: string) => Promise<ModelConfigDetail>;
  preview: (request: ConfigPreview) => Promise<ModelConfigContent>;
  save: (request: ConfigSave) => Promise<ModelConfigDetail>;
  error: (reason: unknown) => string;
};
export const desktopConfigApi: ConfigApi = { read: readModelConfig, preview: previewModelConfig, save: saveModelConfig, error: configError };
