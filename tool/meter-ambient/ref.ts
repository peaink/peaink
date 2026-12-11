// ref.ts -- the reference ambient rule for the ChatGPT dictation pill's meter (designed
// and tuned 2026-11-20 on 46 Typeless recordings, Silero VAD labels; results in
// the ChatGPT dictation spoke's child spoke recording-pill-level-bars-ambient-floor-and-transcribing-overview/). GPTRecordingPill.swift's
// GPTAmbientTracker is its port; tool/test-gpt-dictate.sh holds the two together
// through vectors.ts.
//
// Reference implementation of the chosen rule, written the way the Swift port should read.
// One call per 20 Hz tick with the meter dB (AVAudioRecorder.averagePower); returns the verdict for
// this tick and how many of the immediately preceding ticks must be recoloured as speech.
export class Ambient {
  floor: number | null = null;
  speech = false;
  private pending = 0;              // ticks >= open while not yet speech
  private prev: number | null = null;
  private ring = new Float64Array(40); private rn = 0; private rh = 0;  // last 2 s, for the steady-sound escape
  private hist: { db: number; speech: boolean }[] = [];                 // last 5 ticks, for look-back

  add(db: number): { speech: boolean; recolour: number } {
    if (!(db > -120)) {             // -160 before the first buffer (or digital silence)
      this.speech = false; this.pending = 0; this.prev = null; this.rn = 0;
      this.push(db, false); return { speech: false, recolour: 0 };
    }
    const v = Math.max(db, -90);
    // 1. floor: follows a dip half-way per tick, rises 2 dB/s only while ambient, frozen while speech
    if (this.floor === null) this.floor = v;
    else if (v < this.floor) this.floor += 0.5 * (v - this.floor);
    else if (!this.speech) this.floor = Math.min(this.floor + 0.1, v);
    // 2. steady-sound escape: speech whose last 2 s span < 6 dB is a fan, not a voice
    this.ring[this.rh] = v; this.rh = (this.rh + 1) % 40; if (this.rn < 40) this.rn++;
    if (this.speech && this.rn === 40) {
      let mn = Infinity, mx = -Infinity;
      for (const r of this.ring) { if (r < mn) mn = r; if (r > mx) mx = r; }
      if (mx - mn < 6 && mn > this.floor) this.floor = mn;
    }
    const F = Math.min(Math.max(this.floor, -75), -40);
    const fresh = this.prev === null || db > this.prev - 1.2;   // not just the meter's 48 dB/s release
    let recolour = 0;
    if (!this.speech) {
      if (db >= F + 14) {
        this.pending = this.pending === 0 ? 1 : fresh ? this.pending + 1 : this.pending;
        if (this.pending >= 2) {      // confirmed: a second tick above open with new energy
          this.speech = true; this.pending = 0;
          for (let k = this.hist.length - 1; k >= 0 && recolour < 5; k--) {
            const h = this.hist[k]; if (h.speech || !(h.db > F + 3)) break;
            h.speech = true; recolour++;
          }
        }
      } else this.pending = 0;
    } else if (db < F + 7) {
      const decaying = this.prev !== null && db <= this.prev - 1 && db > F + 3;   // still falling: a decaying word
      if (!decaying) this.speech = false;
    }
    this.prev = db;
    this.push(db, this.speech);
    return { speech: this.speech, recolour };
  }
  private push(db: number, speech: boolean) { this.hist.push({ db, speech }); if (this.hist.length > 5) this.hist.shift(); }
}

/** Final per-tick verdicts after look-back recolouring. */
export function verdicts(x: ArrayLike<number>): Uint8Array {
  const a = new Ambient(), out = new Uint8Array(x.length);
  for (let i = 0; i < x.length; i++) {
    const r = a.add(x[i]);
    out[i] = r.speech ? 1 : 0;
    for (let k = 1; k <= r.recolour; k++) out[i - k] = 1;
  }
  return out;
}
