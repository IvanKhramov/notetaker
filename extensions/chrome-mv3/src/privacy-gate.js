// MAIN content scripts are classic scripts. Install before page-hook at document_start.
(() => {
  function isSending(track, sender, pc, transceiver) {
    if (track?.readyState !== 'live' || track.enabled === false || track.muted ||
        sender?.track !== track || pc?.connectionState !== 'connected' ||
        !['sendrecv', 'sendonly'].includes(transceiver?.currentDirection)) return false;
    try {
      const encodings = sender.getParameters().encodings;
      return Array.isArray(encodings) && encodings.some(e => e.active !== false);
    } catch {
      return false;
    }
  }

  Object.defineProperty(globalThis, Symbol.for('notetaker.isSending'), { value: isSending });
})();
