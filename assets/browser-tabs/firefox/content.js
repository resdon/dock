const extensionApi = globalThis.browser || globalThis.chrome;
const observedMedia = new WeakSet();
let requestedVolume = null;

function mediaElements(root = document) {
  const elements = [];
  if (root instanceof HTMLMediaElement) elements.push(root);
  if (root.querySelectorAll) elements.push(...root.querySelectorAll("audio, video"));
  return elements;
}

function tabVolume() {
  const elements = mediaElements().filter((element) => Number.isFinite(element.volume));
  if (elements.length === 0) return { volumeSupported: false, volume: null };
  return {
    volumeSupported: true,
    volume: elements.reduce((sum, element) => sum + element.volume, 0) / elements.length,
  };
}

function reportVolume() {
  extensionApi.runtime.sendMessage({ type: "tab_media_state", ...tabVolume() }).catch(() => {});
}

function observeElement(element) {
  if (observedMedia.has(element)) return;
  observedMedia.add(element);
  if (requestedVolume !== null) {
    try {
      element.volume = requestedVolume;
    } catch (_) {}
  }
  element.addEventListener("volumechange", reportVolume);
}

function applyVolume(value) {
  requestedVolume = Math.min(1, Math.max(0, value));
  const elements = mediaElements();
  for (const element of elements) {
    observeElement(element);
    try {
      element.volume = requestedVolume;
    } catch (_) {}
  }
  reportVolume();
  return { volumeSupported: elements.length > 0, volume: tabVolume().volume };
}

for (const element of mediaElements()) observeElement(element);
new MutationObserver((records) => {
  for (const record of records) {
    for (const node of record.addedNodes) {
      for (const element of mediaElements(node)) observeElement(element);
    }
  }
  reportVolume();
}).observe(document, { childList: true, subtree: true });
reportVolume();

extensionApi.runtime.onMessage.addListener((message) => {
  if (message?.type === "read_volume") return Promise.resolve(tabVolume());
  if (message?.type === "set_volume" && Number.isFinite(message.volume)) {
    return Promise.resolve(applyVolume(message.volume));
  }
});