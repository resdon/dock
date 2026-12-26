const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

const families = [
  ["Firefox", "firefox", "browser"],
  ["Chromium", "chromium", "chrome"],
];

for (const [label, directory, apiName] of families) {
  test(`${label} extension applies native tab mute commands`, async () => {
    const source = fs.readFileSync(
      path.join(__dirname, `../${directory}/background.js`),
      "utf8",
    );
    const updates = [];
    const warnings = [];
    const tab = {
      id: 12,
      windowId: 3,
      title: "Example",
      active: true,
      audible: true,
      mutedInfo: { muted: false },
    };
    let commandListener;
    const noOpEvent = { addListener() {} };
    const port = {
      onMessage: {
        addListener(callback) {
          commandListener = callback;
        },
      },
      onDisconnect: noOpEvent,
      postMessage() {},
    };
    const api = {
      runtime: {
        connectNative() {
          return port;
        },
        onMessage: noOpEvent,
      },
      tabs: {
        async query() {
          return [tab];
        },
        async update(tabId, properties) {
          updates.push({ tabId, properties });
          if (typeof properties.muted === "boolean") {
            tab.mutedInfo.muted = properties.muted;
          }
          return tab;
        },
        async remove() {},
        async sendMessage() {},
        onCreated: noOpEvent,
        onRemoved: noOpEvent,
        onActivated: noOpEvent,
        onMoved: noOpEvent,
        onAttached: noOpEvent,
        onDetached: noOpEvent,
        onUpdated: noOpEvent,
      },
      windows: {
        onFocusChanged: noOpEvent,
        async update() {},
      },
    };
    let timerId = 0;
    const context = {
      navigator: { userAgent: "Mozilla/5.0" },
      console: {
        warn(...args) {
          warnings.push(args);
        },
      },
      setTimeout() {
        timerId += 1;
        return timerId;
      },
      clearTimeout() {},
    };
    context[apiName] = api;
    vm.runInNewContext(source, context);
    await new Promise((resolve) => setImmediate(resolve));

    assert.equal(typeof commandListener, "function");
    commandListener({ type: "set_tab_mute", tab_id: 12, muted: true });
    await new Promise((resolve) => setImmediate(resolve));
    assert.deepEqual(JSON.parse(JSON.stringify(updates)), [
      { tabId: 12, properties: { muted: true } },
    ]);
    assert.equal(tab.mutedInfo.muted, true);

    commandListener({ type: "set_tab_mute", tab_id: 12, muted: "false" });
    await new Promise((resolve) => setImmediate(resolve));
    assert.equal(updates.length, 1, "invalid mute values are ignored");

    api.tabs.update = async () => {
      throw new Error("tab update rejected");
    };
    commandListener({ type: "set_tab_mute", tab_id: 12, muted: false });
    await new Promise((resolve) => setImmediate(resolve));
    assert.equal(warnings.length, 1, "browser API failures are reported");
    assert.equal(warnings[0][0], "Dock tab command failed");
  });
}