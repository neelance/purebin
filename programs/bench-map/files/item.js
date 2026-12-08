// One item of the map: renders /in/<item>.json to /out/<item>.html.
// Everything before the read of descriptor 3 is the same for every run,
// so the snapshot is taken there: the "build tool" (templates compiled
// into functions, then warmed up) is ready when a run continues.
const fs = require('fs');

const escape = (s) => String(s).replace(/[&<>"]/g, (c) =>
  ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]);

// 300 small templates, compiled as a template engine would.
const templates = [];
for (let i = 0; i < 300; i++) {
  templates.push(new Function('row', 'escape',
    `return '<tr class="t${i}"><td>' + escape(row.name) + '</td><td>' +
       (row.value * ${i + 1}).toFixed(2) + '</td><td>' + escape(row.tags.join(', ')) + '</td></tr>';`));
}
const render = (item) => {
  let html = `<h1>${escape(item.title)}</h1><table>`;
  for (const [i, row] of item.rows.entries()) {
    html += templates[(i * 7 + item.id) % templates.length](row, escape);
  }
  return html + '</table>';
};
render({ id: 0, title: 'warm up', rows: [{ name: 'a', value: 1, tags: ['x'] }] });

const name = fs.readFileSync(3, 'utf8').trim(); // the snapshot is taken here
const item = JSON.parse(fs.readFileSync(`/in/${name}.json`, 'utf8'));
let html = render(item);
// Some work per item past rendering: a checksum over the page.
let sum = 0;
for (let round = 0; round < 4; round++) {
  for (let i = 0; i < html.length; i++) sum = (sum * 31 + html.charCodeAt(i) + round) >>> 0;
}
html += `<!-- ${sum.toString(16)} -->\n`;
fs.mkdirSync('/out', { recursive: true });
fs.writeFileSync(`/out/${name}.html`, html);
