export enum Mood {
  Calm,
  Happy,
}

export function greet(name: string, mood: Mood = Mood.Calm): string {
  return mood === Mood.Happy ? `Hello, ${name}!` : `Hello, ${name}.`;
}
