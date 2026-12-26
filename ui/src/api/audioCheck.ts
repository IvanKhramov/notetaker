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

  let finish!: () => void;
  const finished = new Promise<void>((resolve) => {
    finish = resolve;
  });
  const samples = new Channel<AudioSample>((sample) => {
    if (!sample.running) finish();
    update(sample);
  });
  const started = invoke<void>("start_audio_check", {
    durationSecs: 5,
    samples,
  });
  started.catch((e) => fail(String(e)));
  return () => {
    // Capture is released before the final sample, not when stop returns.
    const stopping = started
      .then(async () => {
        try {
          await invoke("stop_audio_check", { channelId: samples.id });
        } finally {
          await finished;
        }
      })
      .finally(() => {
        if (pendingStop === stopping) pendingStop = undefined;
      });
    pendingStop = stopping;
    return stopping;
  };
}

let pendingStop: Promise<void> | undefined;

export function resetAudioCheckForTests() {
  pendingStop = undefined;
}

export async function audioCheckRunning() {
  // An idle status can race with an earlier start still awaiting admission.
  const cleanup = pendingStop;
  try {
    return (await invoke<{ running: boolean }>("audio_check_status")).running;
  } finally {
    await cleanup;
  }
}
