import { greet, Mood } from "./components";
import { shout } from "./components/shout";
import config from "./data/config.json";
import { padLeft } from "tiny-format";

interface Row {
  name: string;
  score: number;
}

const rows: Row[] = config.players.map((p) => ({ name: p.name, score: p.score }));
rows.sort((a, b) => b.score - a.score);

for (const r of rows) {
  console.log(padLeft(r.name, 8) + " " + r.score);
}
console.log(greet(config.title, Mood.Happy));
console.log(shout(`top: ${rows[0]?.name ?? "nobody"}`));
