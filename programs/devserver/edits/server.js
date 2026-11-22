const isOdd = require('is-odd');
const semver = require('semver');
const { greet } = require('./lib/greet');

console.log(`${greet('world')} (3 is odd: ${isOdd(3)}, 1.2.3 < 1.10.0: ${semver.lt('1.2.3', '1.10.0')})`);
// Stay up, like a server (no networking yet).
setInterval(() => {}, 1 << 30);
