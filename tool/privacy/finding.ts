// finding.ts -- what every layer of the privacy check reports: the file, the line, the class and the match masked to its
// first character and length, so a check's own output never repeats the value it found.
export type Finding = { layer: string; file: string; line: number; cls: string; masked: string };
export const mask = (s: string) => `${[...s][0]}…(${[...s].length})`;
