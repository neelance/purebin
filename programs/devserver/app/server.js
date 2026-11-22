const http = require('http');
const isOdd = require('is-odd');
const { greet } = require('./lib/greet');

http
  .createServer((req, res) => {
    res.end(`${greet('world')} (3 is odd: ${isOdd(3)})\n`);
  })
  .listen(8080, () => console.log('server: listening on port 8080'));
