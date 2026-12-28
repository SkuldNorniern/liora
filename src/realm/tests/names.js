// Variables named like builtins or like the helpers of a test harness are the script's own.
(function () {
  var timeout = 1, global = 2, print = 3, assert = function (a) { return a + 1; }, Set = 7, isNaN = 0,
    parseInt = function () { return "mine"; }, Map = function () { this.own = 1; }, String = function () { return "text"; },
    Math = { floor: function () { return "floor"; } }, JSON = { parse: function () { return "parsed"; } };
  function writes() {
    // Padding, so that this function is compiled at its first call.
    var a = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33];
    var b = ["a long enough text to go over the limit", "another long enough text to go over the limit", "and one more of these long texts"];
    var c = { first: a, second: b, third: [a, b], fourth: { first: a, second: b, third: [a, b], fourth: "the last of the padding texts" } };
    timeout = 11; global += 10; [print] = [13]; for (Set of [27]); isNaN++;
    return [assert(1), parseInt("5"), new Map().own, String(5), Math.floor(1.5), JSON.parse("{}"), typeof c].join();
  }
  console.log(writes(), timeout, global, print, Set, isNaN);
})();
console.log(typeof globalThis.timeout, typeof globalThis.assert, typeof globalThis.parseInt);
// Replaced builtins are the ones that get called.
(function () {
  var random = Math.random, stringify = JSON.stringify, keys = Object.keys, number = Number, seen = [];
  Math.random = function () { return 4; };
  JSON.stringify = function (x) { return "own " + stringify.call(JSON, x); };
  Object.keys = function () { return keys.apply(Object, arguments).concat("extra"); };
  Number = function (x) { return "number " + x; };
  seen.push(Math.random(), JSON.stringify([1]), Object.keys({ a: 1 }).join("+"), Number(5));
  Math.random = random; JSON.stringify = stringify; Object.keys = keys; Number = number;
  console.log(seen.join());
})();
// Errors made without `new` take the same arguments.
console.log([Error, TypeError, RangeError, SyntaxError, URIError, EvalError, ReferenceError].map(function (E) {
  var made = E("m", { cause: 1 });
  return [made instanceof E, made.message, made.cause].join();
}).join(" "));
