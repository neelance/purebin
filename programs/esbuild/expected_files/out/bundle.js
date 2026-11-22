var __create = Object.create;
var __defProp = Object.defineProperty;
var __getOwnPropDesc = Object.getOwnPropertyDescriptor;
var __getOwnPropNames = Object.getOwnPropertyNames;
var __getProtoOf = Object.getPrototypeOf;
var __hasOwnProp = Object.prototype.hasOwnProperty;
var __commonJS = (cb, mod) => function __require() {
  try {
    return mod || (0, cb[__getOwnPropNames(cb)[0]])((mod = { exports: {} }).exports, mod), mod.exports;
  } catch (e) {
    throw mod = 0, e;
  }
};
var __copyProps = (to, from, except, desc) => {
  if (from && typeof from === "object" || typeof from === "function") {
    for (let key of __getOwnPropNames(from))
      if (!__hasOwnProp.call(to, key) && key !== except)
        __defProp(to, key, { get: () => from[key], enumerable: !(desc = __getOwnPropDesc(from, key)) || desc.enumerable });
  }
  return to;
};
var __toESM = (mod, isNodeMode, target) => (target = mod != null ? __create(__getProtoOf(mod)) : {}, __copyProps(
  // If the importer is in node compatibility mode or this is not an ESM
  // file that has been converted to a CommonJS file using a Babel-
  // compatible transform (i.e. "__esModule" has not been set), then set
  // "default" to the CommonJS "module.exports" for node compatibility.
  isNodeMode || !mod || !mod.__esModule ? __defProp(target, "default", { value: mod, enumerable: true }) : target,
  mod
));

// node_modules/tiny-format/lib/index.js
var require_lib = __commonJS({
  "node_modules/tiny-format/lib/index.js"(exports) {
    exports.padLeft = function padLeft2(s, width) {
      while (s.length < width) s = " " + s;
      return s;
    };
    exports.padRight = function padRight(s, width) {
      while (s.length < width) s = s + " ";
      return s;
    };
  }
});

// src/components/index.ts
function greet(name, mood = 0 /* Calm */) {
  return mood === 1 /* Happy */ ? `Hello, ${name}!` : `Hello, ${name}.`;
}

// src/components/shout.ts
var shout = (s) => s.toUpperCase() + "!";

// src/data/config.json
var config_default = {
  title: "purebin league",
  players: [
    { name: "ada", score: 31 },
    { name: "grace", score: 42 },
    { name: "linus", score: 17 }
  ],
  unused: "tree-shaken away"
};

// src/main.ts
var import_tiny_format = __toESM(require_lib());
var rows = config_default.players.map((p) => ({ name: p.name, score: p.score }));
rows.sort((a, b) => b.score - a.score);
for (const r of rows) {
  console.log((0, import_tiny_format.padLeft)(r.name, 8) + " " + r.score);
}
console.log(greet(config_default.title, 1 /* Happy */));
console.log(shout(`top: ${rows[0]?.name ?? "nobody"}`));
