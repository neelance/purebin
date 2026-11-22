const isOdd = require('is-odd');
const { greet } = require('./lib/greet');

console.log(`${greet('world')} (3 is odd: ${isOdd(3)})`);
// Stay up, like a server (no networking yet).
setInterval(() => {}, 1 << 30);
