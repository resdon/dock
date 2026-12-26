const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

const contentSource = fs.readFileSync(
  path.join(__dirname, "../firefox/content.js"),
  "utf8",
);

function runContentScript(elements) {
  let messageListener;
  const outboundMessages = [];
  const browser = {
    runtime: {
      sendMessage(message) {
        outboundMessages.push(message);
        return Promise.resolve();
      },
      onMessage: {
        addListener(callback) {
          messageListener = callback;
        },
      },
    },
  };
  class FakeMediaElement {}
  class FakeMutationObserver {
    observe() {}
  }
  const document = { querySelectorAll: () => elements };
  vm.runInNewContext(contentSource, {
    browser,
    document,
    HTMLMediaElement: FakeMediaElement,
    MutationObserver: FakeMutationObserver,
  });
  return { elements, messageListener, outboundMessages };
}

test("tab media volume can be read and independently adjusted", async () => {
  const media = { volume: 0.4, addEventListener() {} };
  const { elements, messageListener } = runContentScript([media]);
  const otherTabMedia = { volume: 0.9, addEventListener() {} };
  const otherTab = runContentScript([otherTabMedia]);

  assert.deepEqual(JSON.parse(JSON.stringify(await messageListener({ type: "read_volume" }))), {
    volumeSupported: true,
    volume: 0.4,
  });
  assert.deepEqual(
    JSON.parse(JSON.stringify(await messageListener({ type: "set_volume", volume: 0.73 }))),
    { volumeSupported: true, volume: 0.73 },
  );
  assert.equal(elements[0].volume, 0.73);
  assert.equal(otherTab.elements[0].volume, 0.9);
  await otherTab.messageListener({ type: "set_volume", volume: 0.2 });
  assert.equal(otherTab.elements[0].volume, 0.2);
  assert.equal(elements[0].volume, 0.73);
});

test("tabs without HTML media elements report volume as unavailable", async () => {
  const { messageListener } = runContentScript([]);

  assert.deepEqual(JSON.parse(JSON.stringify(await messageListener({ type: "read_volume" }))), {
    volumeSupported: false,
    volume: null,
  });
  assert.deepEqual(
    JSON.parse(JSON.stringify(await messageListener({ type: "set_volume", volume: 0.5 }))),
    { volumeSupported: false, volume: null },
  );
});