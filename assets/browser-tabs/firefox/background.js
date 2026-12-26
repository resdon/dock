const extensionApi = globalThis.browser || globalThis.chrome;
let browserKind = (() => {
  if (globalThis.browser) return "firefox";
  const userAgent = globalThis.navigator?.userAgent || "";
  const brands = globalThis.navigator?.userAgentData?.brands || [];
  if (userAgent.includes("Edg/")) return "edge";
  if (userAgent.includes("Vivaldi")) return "vivaldi";
  if (userAgent.includes("Brave")) return "brave";
  if (brands.some((brand) => brand.brand === "Google Chrome")) return "google_chrome";
  return "chromium";
})();
const nativeHostName = "org.dock.browser_tabs";
const mediaByTab = new Map();
const requestedVolumes = new Map();

let nativePort = null;
let snapshotTimer = null;

function sendNative(message) {
  if (!nativePort) return;
  try {
    nativePort.postMessage(message);
  } catch (_) {
    nativePort = null;
  }
}

function mediaSummary(tabId) {
  const frames = mediaByTab.get(tabId);
  if (!frames) return { volumeSupported: false, volume: null };
  const volumes = [...frames.values()]
    .filter((state) => state.volumeSupported && Number.isFinite(state.volume))
    .map((state) => Math.min(1, Math.max(0, state.volume)));
  if (volumes.length === 0) return { volumeSupported: false, volume: null };
  return {
    volumeSupported: true,
    volume: volumes.reduce((sum, volume) => sum + volume, 0) / volumes.length,
  };
}

async function postSnapshot() {
  if (!nativePort) return;
  try {
    const tabs = await extensionApi.tabs.query({});
    const snapshot = tabs
      .filter((tab) => Number.isSafeInteger(tab.id) && Number.isSafeInteger(tab.windowId))
      .map((tab) => {
        const media = mediaSummary(tab.id);
        return {
          tabId: tab.id,
          windowId: tab.windowId,
          title: tab.title || "Untitled tab",
          active: Boolean(tab.active),
          audible: Boolean(tab.audible),
          muted: Boolean(tab.mutedInfo && tab.mutedInfo.muted),
          volumeSupported: media.volumeSupported,
          volume: media.volume,
        };
      });
    sendNative({ type: "snapshot", browser: browserKind, tabs: snapshot });
  } catch (_) {
    // A browser can invalidate a tab between query and snapshot; the next event retries.
  }
}

function scheduleSnapshot() {
  if (snapshotTimer !== null) clearTimeout(snapshotTimer);
  snapshotTimer = setTimeout(() => {
    snapshotTimer = null;
    void postSnapshot();
  }, 80);
}

async function sendToFrame(tabId, frameId, message) {
  try {
    await extensionApi.tabs.sendMessage(tabId, message, { frameId });
  } catch (_) {
    // Restricted and unloaded pages do not have a controllable content script.
  }
}

async function handleCommand(command) {
  if (!command || !Number.isSafeInteger(command.tab_id)) return;
  const tabId = command.tab_id;
  try {
    if (command.type === "activate_tab" && Number.isSafeInteger(command.window_id)) {
      await extensionApi.windows.update(command.window_id, { focused: true });
      await extensionApi.tabs.update(tabId, { active: true });
    } else if (command.type === "close_tab") {
      await extensionApi.tabs.remove(tabId);
    } else if (command.type === "set_tab_mute" && typeof command.muted === "boolean") {
      await extensionApi.tabs.update(tabId, { muted: command.muted });
    } else if (command.type === "set_tab_volume" && Number.isFinite(command.volume)) {
      const volume = Math.min(1, Math.max(0, command.volume));
      requestedVolumes.set(tabId, volume);
      const frameIds = [...(mediaByTab.get(tabId)?.keys() || [0])];
      await Promise.all(frameIds.map((frameId) =>
        sendToFrame(tabId, frameId, { type: "set_volume", volume })
      ));
    }
  } catch (error) {
    console.warn("Dock tab command failed", command.type, tabId, error);
  }
  scheduleSnapshot();
}

function connectNative() {
  try {
    nativePort = extensionApi.runtime.connectNative(nativeHostName);
  } catch (_) {
    nativePort = null;
    setTimeout(connectNative, 15000);
    return;
  }
  nativePort.onMessage.addListener((command) => void handleCommand(command));
  nativePort.onDisconnect.addListener(() => {
    nativePort = null;
    setTimeout(connectNative, 15000);
  });
  sendNative({ type: "register", browser: browserKind });
  scheduleSnapshot();
}

async function initializeBrowserKind() {
  if (globalThis.browser || typeof globalThis.navigator?.brave?.isBrave !== "function") return;
  try {
    if (await globalThis.navigator.brave.isBrave()) browserKind = "brave";
  } catch (_) {
    // User-agent branding already selected a best-effort Chromium-family value.
  }
}

extensionApi.runtime.onMessage.addListener((message, sender) => {
  if (message?.type !== "tab_media_state" || !Number.isSafeInteger(sender.tab?.id)) return;
  const tabId = sender.tab.id;
  const frameId = Number.isSafeInteger(sender.frameId) ? sender.frameId : 0;
  const frames = mediaByTab.get(tabId) || new Map();
  const volume = Number.isFinite(message.volume)
    ? Math.min(1, Math.max(0, message.volume))
    : null;
  frames.set(frameId, {
    volumeSupported: Boolean(message.volumeSupported) && volume !== null,
    volume,
  });
  mediaByTab.set(tabId, frames);
  const requestedVolume = requestedVolumes.get(tabId);
  if (requestedVolume !== undefined) {
    void sendToFrame(tabId, frameId, { type: "set_volume", volume: requestedVolume });
  }
  scheduleSnapshot();
});

extensionApi.tabs.onCreated.addListener(scheduleSnapshot);
extensionApi.tabs.onRemoved.addListener((tabId) => {
  mediaByTab.delete(tabId);
  requestedVolumes.delete(tabId);
  scheduleSnapshot();
});
extensionApi.tabs.onActivated.addListener(scheduleSnapshot);
extensionApi.tabs.onMoved.addListener(scheduleSnapshot);
extensionApi.tabs.onAttached.addListener(scheduleSnapshot);
extensionApi.tabs.onDetached.addListener(scheduleSnapshot);
extensionApi.tabs.onUpdated.addListener((tabId, changeInfo) => {
  if (changeInfo.status === "loading") mediaByTab.delete(tabId);
  scheduleSnapshot();
});
extensionApi.windows.onFocusChanged.addListener(scheduleSnapshot);

void initializeBrowserKind().then(connectNative);