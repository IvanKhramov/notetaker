import { Channel, invoke } from "@tauri-apps/api/core";

export type AudioSample = {
  elapsed_ms: number;
  duration_ms: number;
  mic_level: number;
  system_level: number;
  mic_peak: number;
  system_peak: number;
  mic_clipping: boolean;
  mic_silent: boolean;
  system_silent: boolean;
  running: boolean;
  summary: string;
  error?: boolean;
};

export const demoAudio = () => !("__TAURI_INTERNALS__" in window);

export function startAudioCheck(
  update: (sample: AudioSample) => void,
  fail: (message: string) => void,
) {
  if (demoAudio()) {
    const start = Date.now();
    const timer = window.setInterval(() => {
      const elapsed = Math.min(Date.now() - start, 5000);
      const running = elapsed < 5000;
      if (!running) window.clearInterval(timer);
      const mic = 0.45 + 0.35 * Math.sin(elapsed * 0.008);
      const system = 0.53 + 0.3 * Math.cos(elapsed * 0.007);
      update({
        elapsed_ms: elapsed,
        duration_ms: 5000,
        mic_level: mic,
        system_level: system,
        mic_peak: mic + 0.1,
        system_peak: system + 0.1,
        mic_clipping: false,
        mic_silent: false,
        system_silent: false,
        running,
        summary: running ? "" : "Репетиция завершена",
      });
    }, 100);
    return () => window.clearInterval(timer);
  }

  const samples = new Channel<AudioSample>(update);
  const started = invoke<void>("start_audio_check", {
    durationSecs: 5,
    samples,
  });
  let cancelled = false;
  started.catch((e) => {
    if (!cancelled) fail(String(e));
  });
  return () => {
    if (cancelled) return;
    cancelled = true;
    samples.onmessage = () => {};
    // Wait for admission. A delayed cleanup must never stop a newer check.
    void started.then(
      () =>
        invoke("stop_audio_check", { channelId: samples.id }).catch((e) =>
          fail(String(e)),
        ),
      () => {}, // Rejected starts have no capture to stop.
    );
  };
}
