import { describe, expect, it } from "vitest";
import { validateForm, type AutomationConfig } from "./automation";
const config: AutomationConfig = { id: "id", session_id: "codex:home:session", schedule: { kind: "interval", start_at_ms: 0, every_ms: 180_000 }, text: "继续", max_sends: null };
describe("automation form boundaries", () => {
  it("accepts an unlimited three-minute interval and rejects unsafe bounds", () => {
    expect(validateForm(config)).toBeNull();
    expect(validateForm({ ...config, max_sends: 0 })).not.toBeNull();
    expect(validateForm({ ...config, schedule: { kind: "interval", start_at_ms: 0, every_ms: 0 } })).not.toBeNull();
    expect(validateForm({ ...config, text: "界".repeat(2800) })).not.toBeNull();
  });
  it("rejects past one-time schedules and invalid timezones", () => {
    expect(validateForm({ ...config, schedule: { kind: "once", at_ms: 99 } }, 100)).not.toBeNull();
    expect(validateForm({ ...config, schedule: { kind: "daily", hour: 9, minute: 30, time_zone: "Asia/Shanghai" } })).toBeNull();
    expect(validateForm({ ...config, schedule: { kind: "daily", hour: 9, minute: 30, time_zone: "Mars/Test" } })).not.toBeNull();
  });
  it("does not permit terminal control characters in Claude messages", () => {
    expect(validateForm({ ...config, session_id: "claude:home:session", schedule: { kind: "once", at_ms: Date.now() + 60000 }, text: "first\nsecond" })).not.toBeNull();
    // ADR0506: with the Hook-delivered heartbeat gone, every Claude message is a single terminal line.
    expect(validateForm({ ...config, session_id: "claude:home:session", text: "单行 中文" })).toBeNull();
    expect(validateForm({ ...config, session_id: "claude:home:session", text: "bad\u001b" })).not.toBeNull();
    expect(validateForm({ ...config, text: "first\nsecond" })).toBeNull();
  });
});
