export const RATE = 16000;
export const THRESHOLD = 0.00316;

export function downmix(planes) {
  const mono = new Float32Array(planes[0].length);
  for (const plane of planes) {
    if (plane.length !== mono.length) throw new RangeError('Unequal channel lengths');
    for (let i = 0; i < mono.length; i++) mono[i] += plane[i] / planes.length;
  }
  return mono;
}

export function rms(samples) {
  let energy = 0;
  for (const sample of samples) energy += sample * sample;
  return Math.sqrt(energy / samples.length) || 0;
}

// The pre-roll is always a single non-silent packet adjacent to speech.
export class SoftGate {
  reset() { this.previous = null; }

  push(packet, level) {
    const previous = this.previous;
    this.reset();
    if (level >= THRESHOLD) return previous ? [previous, packet] : [packet];
    if (level > 0 && new Int16Array(packet.pcm).some(sample => sample !== 0)) this.previous = packet;
    return [];
  }
}

export class AudioPipeline {
  constructor(emit) {
    this.emit = emit;
    this.gate = new SoftGate();
    this.samples = new Float32Array(RATE);
    this.reset();
  }

  reset() {
    this.rate = this.filled = this.phase = this.sum = 0;
    this.gate.reset();
  }

  flush() {
    if (this.filled) this.packet();
    this.reset();
  }

  packet() {
    const samples = this.samples.subarray(0, this.filled);
    const pcm = new ArrayBuffer(samples.length * 2);
    const view = new DataView(pcm);
    for (let i = 0; i < samples.length; i++) {
      const value = Math.round(samples[i] * 32768);
      view.setInt16(i * 2, Math.min(32767, Math.max(-32768, value)), true);
    }
    const ts = this.start;
    this.start += samples.length * 1000 / RATE;
    const packet = { ts, latestTs: this.start, sampleRate: RATE, pcm };
    for (const ready of this.gate.push(packet, rms(samples))) this.emit(ready);
    this.filled = 0;
  }

  push(planes, rate, ts) {
    if (!Number.isInteger(rate) || rate <= 0 || !Number.isFinite(ts)) throw new RangeError('Bad audio clock');
    if (this.rate && (this.rate !== rate || Math.abs(ts - this.next) > 40)) this.flush();
    if (!this.rate) {
      this.rate = rate;
      this.next = this.start = ts;
    }
    const mono = downmix(planes);
    this.next += mono.length * 1000 / rate;
    // Integer ticks: one input covers RATE ticks, one output covers rate.
    // A boundary sample can contribute to two adjacent averaging windows.
    for (const sample of mono) {
      let remaining = RATE;
      while (remaining) {
        const weight = Math.min(remaining, rate - this.phase);
        this.sum += sample * weight;
        this.phase += weight;
        remaining -= weight;
        if (this.phase === rate) {
          this.samples[this.filled++] = this.sum / rate;
          this.sum = this.phase = 0;
          if (this.filled === RATE) this.packet();
        }
      }
    }
  }
}
