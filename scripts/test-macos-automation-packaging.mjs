import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { test } from 'node:test';

const root = new URL('../apps/desktop/src-tauri/', import.meta.url);
const config = JSON.parse(readFileSync(new URL('tauri.conf.json', root), 'utf8'));
test('macOS bundle and dev app explain shared automation and permission-free hooks', () => {
    assert.equal(config.bundle.macOS.infoPlist, 'Info.plist');
    assert.equal(config.bundle.macOS.entitlements, 'entitlements.plist');
    for (const path of ['Info.plist', 'dev-app/Info.plist']) {
        const content = readFileSync(new URL(path, root), 'utf8');
        assert.match(content, /NSAppleEventsUsageDescription/);
        assert.match(content, /discover terminal and IDE windows/);
        assert.match(content, /open native terminal sessions/);
        assert.match(content, /scheduled messages and stopping replies/);
        assert.match(content, /when enhanced window control is enabled/);
        assert.match(content, /Failure continuation uses native hooks and does not require window-control permissions/);
        assert.doesNotMatch(content, /heartbeat/);
        assert.doesNotMatch(content, /submit your configured continuation/);
        if (process.platform === 'darwin') execFileSync('/usr/bin/plutil', ['-lint', new URL(path, root).pathname]);
    }
    const entitlements = readFileSync(new URL('entitlements.plist', root), 'utf8');
    assert.match(entitlements, /com\.apple\.security\.automation\.apple-events/);
    assert.doesNotMatch(entitlements, /disable-library-validation|allow-unsigned-executable-memory/);
});

test('retired Terminal continuation implementation and probes stay removed', () => {
    const repo = new URL('../', import.meta.url);
    for (const path of [
        'crates/platform/src/macos/terminal_continuation.rs',
        'crates/platform/src/macos/terminal_continuation.js',
        'crates/platform/examples/terminal_continuation_probe.rs',
        'apps/service/examples/terminal_guard_probe.rs',
        'scripts/native/claude_macos_terminal_probe.py',
        'scripts/native/claude_terminal_input_probe.py',
        'scripts/native/test_claude_terminal_input_probe.py',
        'scripts/test-terminal-continuation.mjs',
        'scripts/test-terminal-continuation-packaging.mjs',
    ]) assert.equal(existsSync(new URL(path, repo)), false, path);
    for (const path of ['crates/platform/src/contracts.rs', 'crates/platform/src/macos.rs', 'crates/platform/src/testing.rs']) {
        assert.doesNotMatch(readFileSync(new URL(path, repo), 'utf8'), /submit_terminal_continuation|SubmitContinuation|continuation_ready/);
    }
});
