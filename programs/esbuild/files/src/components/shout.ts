export const shout = (s: string): string => s.toUpperCase() + "!";

// Never imported: tree shaking drops it.
export const whisper = (s: string): string => s.toLowerCase();
