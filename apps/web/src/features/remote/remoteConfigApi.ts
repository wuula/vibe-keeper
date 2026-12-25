import type { ConfigApi, ConnectionDiagnostic, ModelConfigList, ModelConfigSummary } from "../model-configs/modelConfigs";
import { RemoteHttpError, RemoteTimeoutError, remoteErrorMessage, remoteRequest } from "./remote";
import { translate as t } from "../../i18n";

const path = (id: string, action = "") => `/v1/model-configs/${encodeURIComponent(id)}${action}`;
export const listRemoteConfigs = (): Promise<ModelConfigList> => remoteRequest("/v1/model-configs");
export const removeRemoteConfig = (config: ModelConfigSummary): Promise<ModelConfigList> => remoteRequest(path(config.config_id, "/remove"), { expected_revision: config.revision });
export const diagnoseRemoteConfig = (config: ModelConfigSummary): Promise<ConnectionDiagnostic> => remoteRequest(path(config.config_id, "/diagnose"), { expected_revision: config.revision });

export function remoteConfigError(reason: unknown): string {
  if (reason instanceof RemoteTimeoutError && reason.mutation) return t("结果未确认，请刷新配置列表核对；不会自动重试。");
  if (reason instanceof RemoteHttpError) {
    if (reason.code === "model_config_not_found") return t("这份配置已被删除，请刷新配置列表。");
    if (reason.status === 404 || reason.status === 405) return t("电脑端版本较旧，请更新后再管理模型配置。");
    if (reason.status === 409) return t("配置已在别处修改，或刚才的保存已经生效；请刷新配置列表核对。");
    if (reason.status === 501) return t("这份配置不支持在手机上进行此操作，请在电脑上处理。");
    if (reason.status === 400 || reason.status === 422) return t("内容未被接受，请检查名称、必填项和配置格式。");
  }
  return remoteErrorMessage(reason);
}

/** ADR0579: the same operations as the computer's editor; the computer stores the result. */
export const remoteConfigApi: ConfigApi = {
  read: (id) => remoteRequest(path(id)),
  preview: (request) => remoteRequest("/v1/model-configs/preview", request),
  save: (request) => remoteRequest("/v1/model-configs", request),
  error: remoteConfigError,
};
