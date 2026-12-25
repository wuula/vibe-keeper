import { expect, test } from "vitest";
import { remoteConfigError } from "./remoteConfigApi";
import { RemoteHttpError, RemoteTimeoutError } from "./remote";

test("errors separate an old computer version, a deleted configuration and an unconfirmed save", () => {
  expect(remoteConfigError(new RemoteHttpError(404))).toContain("版本较旧");
  expect(remoteConfigError(new RemoteHttpError(404, "model_config_not_found"))).toContain("已被删除");
  expect(remoteConfigError(new RemoteHttpError(409, "model_config_stale"))).toContain("刷新配置列表");
  expect(remoteConfigError(new RemoteTimeoutError(true))).toContain("不会自动重试");
});
