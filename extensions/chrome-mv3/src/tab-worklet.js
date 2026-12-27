class TabInput extends AudioWorkletProcessor {
  process([planes]) {
    if (planes.length) this.port.postMessage({ planes, currentTime });
    // The direct source → destination connection is responsible for playback.
    return true;
  }
}
registerProcessor('notetaker-tab-input', TabInput);
