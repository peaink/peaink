#!/usr/bin/env bun
// trackpad-fixtures -- writes the synthetic touch sequences under tool/fixtures/trackpad/ that dictation-core's
// trackpad tests (`every_recorded_fixture_fires_as_named`) and tool/test-trackpad.sh play through the three-finger
// click. Each file is in the format `dictation trackpad record` writes, so the owner's own recordings sit beside them
// and are checked the same way: a name starting `fire-` must run the action exactly once, `nofire-` never, and no file
// may lose a click (a held down neither fired nor given back).
//
// What the sequences assume about macOS, from the sources in the pull request: with three finger drag on, the system
// sends its own left mouse down as three fingers touch and its up after they lift (a short grace later); a physical
// click sends the trackpad's button state and, with three finger drag off, a left mouse down and up while it is held.
// Frames arrive about every 11 ms while a finger touches. Positions are millimetres on a 156 x 96 mm trackpad.
//
// Run: bun tool/trackpad-fixtures.ts          (writes the files)
//      bun tool/trackpad-fixtures.ts --check  (exit 1 when a file differs from what this would write)

import { mkdirSync, readFileSync, writeFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

const DIR = join(import.meta.dir, "fixtures", "trackpad");
const PAD = 1;
const STEP = 11;

type Touch = { id: number; x: number; y: number; major?: number; state?: number; p?: number };
type Line = Record<string, unknown>;

class Seq {
  t = 0;
  lines: Line[] = [];
  constructor(drag: boolean) {
    this.lines.push({ t: 0, start: { three_finger_drag: drag } });
  }
  frame(touches: Touch[], n = 1): this {
    for (let i = 0; i < n; i++) {
      this.t += STEP;
      this.lines.push({
        t: this.t,
        frame: {
          pad: PAD,
          touches: touches.map((c) => ({ id: c.id, state: c.state ?? 4, x_mm: +c.x.toFixed(2), y_mm: +c.y.toFixed(2), major: c.major ?? 10, ...(c.p === undefined ? {} : { pressure: c.p }) })),
        },
      });
    }
    return this;
  }
  /// Fingers moving by (dx, dy) mm in total over n frames.
  move(from: Touch[], dx: number, dy: number, n: number): Touch[] {
    let cur = from;
    for (let i = 1; i <= n; i++) {
      cur = from.map((c) => ({ ...c, x: c.x + (dx * i) / n, y: c.y + (dy * i) / n }));
      this.frame(cur);
    }
    return cur;
  }
  button(down: boolean): this {
    this.t += 1;
    this.lines.push({ t: this.t, button: { pad: PAD, pressed: down ? 1 : 0, released: down ? 0 : 1 } });
    return this;
  }
  mouse(type: "down" | "up" | "dragged"): this {
    this.t += 1;
    this.lines.push({ t: this.t, mouse: { type } });
    return this;
  }
  wait(ms: number): this {
    this.t += ms;
    return this;
  }
  text(): string {
    return this.lines.map((l) => JSON.stringify(l)).join("\n") + "\n";
  }
}

const fingers = (n: number, dx = 0, dy = 0): Touch[] => [40, 60, 80, 100, 120].slice(0, n).map((x, i) => ({ id: i + 1, x: x + dx, y: 30 + (i % 2) * 2 + dy }));
const palm: Touch = { id: 9, x: 20, y: 5, major: 45 };

/// Fingers landing one frame apart.
function land(s: Seq, f: Touch[]): void {
  for (let k = 1; k <= f.length; k++) s.frame(f.slice(0, k));
}

/// A physical press with three finger drag on: the system's down as the fingers touch, the button, its up after lift.
function pressDragOn(s: Seq, f: Touch[], hold = 120): void {
  land(s, f);
  s.mouse("down").frame(f, 20).button(true).frame(f, Math.round(hold / STEP)).button(false).frame(f, 3).frame([]).wait(300).mouse("up");
}

const cases: Record<string, Seq> = {};
const add = (name: string, drag: boolean, build: (s: Seq) => void) => {
  const s = new Seq(drag);
  build(s);
  cases[name] = s;
};

add("fire-three-finger-press-drag-on", true, (s) => pressDragOn(s, fingers(3)));
add("fire-three-finger-press-drag-off", false, (s) => {
  land(s, fingers(3));
  s.frame(fingers(3), 15).button(true).mouse("down").frame(fingers(3), 10).button(false).mouse("up").frame(fingers(3), 2).frame([]);
});
add("fire-three-finger-press-fingertips-roll", true, (s) => {
  land(s, fingers(3));
  s.mouse("down").frame(fingers(3), 10).button(true);
  s.move(fingers(3), 1.2, -0.8, 8);
  s.button(false).frame(fingers(3, 1.2, -0.8), 2).frame([]).wait(300).mouse("up");
});
add("fire-three-finger-press-after-a-long-rest", true, (s) => pressDragOn(s, fingers(3), 200));
add("fire-three-finger-press-a-finger-lifts-first", true, (s) => {
  land(s, fingers(3));
  s.mouse("down").frame(fingers(3), 15).button(true).frame(fingers(3), 8).frame(fingers(2), 2).button(false).frame(fingers(2), 2).frame([]).wait(300).mouse("up");
});
add("nofire-light-tap-look-up", true, (s) => {
  // Look Up on a three-finger tap: the system sends no mouse event at all.
  land(s, fingers(3));
  s.frame(fingers(3), 4).frame([]);
});
add("nofire-light-tap-drag-on", true, (s) => {
  land(s, fingers(3));
  s.mouse("down").frame(fingers(3), 4).frame([]).wait(300).mouse("up");
});
add("nofire-light-tap-click-after-lift", false, (s) => {
  land(s, fingers(3));
  s.frame(fingers(3), 4).frame([]).mouse("down").mouse("up");
});
add("nofire-three-finger-swipe", true, (s) => {
  land(s, fingers(3));
  s.move(fingers(3), 60, 0, 12);
  s.frame([]);
});
add("nofire-three-finger-drag", true, (s) => {
  land(s, fingers(3));
  s.mouse("down");
  const end = s.move(fingers(3), 30, 10, 20);
  s.mouse("dragged").frame(end, 2).frame([]).wait(400).mouse("up");
});
add("nofire-three-finger-drag-down-on-movement", false, (s) => {
  land(s, fingers(3));
  const end = s.move(fingers(3), 20, 0, 10);
  s.mouse("down").move(end, 20, 0, 10);
  s.frame([]).mouse("up");
});
add("nofire-short-drag-then-lift", true, (s) => {
  land(s, fingers(3));
  s.mouse("down");
  s.move(fingers(3), 2, 0, 6);
  s.frame([]).wait(400).mouse("up");
});
add("nofire-press-then-drag", true, (s) => {
  land(s, fingers(3));
  s.mouse("down").frame(fingers(3), 10).button(true);
  s.move(fingers(3), 25, 0, 15);
  s.button(false).frame([]).wait(300).mouse("up");
});
add("nofire-press-then-drag-drag-off", false, (s) => {
  land(s, fingers(3));
  s.frame(fingers(3), 10).button(true).mouse("down");
  s.move(fingers(3), 25, 0, 15);
  s.button(false).mouse("up").frame([]);
});
for (const n of [1, 2, 4, 5]) {
  add(`nofire-${["", "one", "two", "", "four", "five"][n]}-finger-click`, false, (s) => {
    land(s, fingers(n));
    s.frame(fingers(n), 10).button(true).mouse("down").frame(fingers(n), 8).button(false).mouse("up").frame([]);
  });
  add(`nofire-${["", "one", "two", "", "four", "five"][n]}-finger-click-drag-on`, true, (s) => {
    land(s, fingers(n));
    s.frame(fingers(n), 10).button(true).mouse("down").frame(fingers(n), 8).button(false).mouse("up").frame([]);
  });
}
add("nofire-resting-palm-click", false, (s) => {
  s.frame([palm], 5).button(true).mouse("down").frame([palm], 8).button(false).mouse("up").frame([]);
});
add("nofire-palm-and-two-fingers-click", true, (s) => {
  const f = [palm, { id: 8, x: 30, y: 4, major: 12 }, { id: 1, x: 70, y: 40 }];
  s.frame(f, 5).button(true).mouse("down").frame(f, 8).button(false).mouse("up").frame([]);
});
add("nofire-three-fingers-and-a-palm-press", true, (s) => {
  const f = [...fingers(3), palm];
  land(s, f);
  s.frame(f, 10).button(true).mouse("down").frame(f, 8).button(false).mouse("up").frame([]);
});
add("nofire-fourth-finger-lands-during-press", true, (s) => {
  land(s, fingers(3));
  s.mouse("down").frame(fingers(3), 10).button(true).frame(fingers(4), 5).button(false).frame([]).wait(300).mouse("up");
});
add("nofire-press-held-too-long", true, (s) => pressDragOn(s, fingers(3), 1700));
// The pressure rule (2026-12-26, the owner's second try-out): three fingers whose pressure sum only drifts up while
// three finger drag's own down is held never fire, however long they rest. Levels as recorded: the first try's lost
// step rose 46, 67, 85, 109, 105 with the down at 106 and peaked at 120; the third step's resting hand reached 154
// before it pressed.
const withSum = (sum: number) => fingers(3).map((f) => ({ ...f, p: sum / 3 }));
add("nofire-resting-fingers-peak-120-with-three-finger-drags-down", true, (s) => {
  land(s, fingers(3));
  for (const v of [46, 67, 85, 109, 105]) s.frame(withSum(v), 9);
  s.mouse("down");
  for (const v of [106, 119, 120, 110]) s.frame(withSum(v), 4);
  s.frame([]).wait(400).mouse("up");
});
add("nofire-resting-fingers-drift-to-154-with-three-finger-drags-down", true, (s) => {
  land(s, fingers(3));
  for (const v of [49, 78, 90, 99, 101]) s.frame(withSum(v), 6);
  s.mouse("down");
  for (let v = 100; v <= 154; v += 2) s.frame(withSum(v), 3);
  s.frame(withSum(120), 3).frame([]).wait(400).mouse("up");
});
add("fire-three-finger-press-by-pressure-alone", true, (s) => {
  // As recorded in the second try's quick press: the sum climbs past 200 and the click's own down comes on the way.
  land(s, fingers(3));
  for (const v of [33, 64, 93, 122, 163]) s.frame(withSum(v), 2);
  s.mouse("down");
  for (const v of [240, 307, 382, 351, 297, 137]) s.frame(withSum(v), 2);
  s.mouse("up").frame([]);
});

const check = process.argv.includes("--check");
mkdirSync(DIR, { recursive: true });
let differs = 0;
for (const [name, s] of Object.entries(cases)) {
  const path = join(DIR, `${name}.jsonl`);
  const text = s.text();
  if (check) {
    let old = "";
    try {
      old = readFileSync(path, "utf8");
    } catch {}
    if (old !== text) {
      console.error(`differs: ${path}`);
      differs++;
    }
  } else writeFileSync(path, text);
}
if (check) {
  const known = new Set(Object.keys(cases).map((n) => `${n}.jsonl`));
  const extra = readdirSync(DIR).filter((f) => f.endsWith(".jsonl") && !known.has(f) && !f.startsWith("recorded-"));
  for (const f of extra) console.error(`not written by this script (name owner recordings recorded-*): ${f}`);
  process.exit(differs || extra.length ? 1 : 0);
}
console.log(`wrote ${Object.keys(cases).length} fixtures to ${DIR}`);
