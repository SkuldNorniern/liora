function refused(text) { try { new Function(text); return false; } catch (e) { return true; } }
var ok = [
  'var async = 1; return async;', 'async(1); function async() {}', 'debugger; return 1;', '[{ a = 1 }] = x;', '({ b: { a = 1 } } = x);',
  'for ({ a = 1 } of x) ;', 'for ([a.b] of x) ;', 'for (a.b in x) ;', 'for ({ c: { d }, ...e.f } of x) ;', 'break_: for (;;) { break\nbreak_ }',
  '(-1) ** 2;', '++a ** 2;', '(a || b) ?? c;', 'a ?? (b && c);', 'let\nx;', 'var let = 1; let;', 'for (let in x) ;', '(a?.b).c = 1;', 'new new A()();', 'new a.b`c`;',
  'var o = { async, get, set, let, yield, await };', 'var { let: a, async } = x;', 'function yield() {} function await() {}', 'class A { get; set; static; async; static async; "a"() {} }',
  'class A { async\nfoo() {} }', 'x = yield => yield;', 'x = async => async;', 'x = async async => 1;', 'a\n++\nb', '010; "\\01";', '"a"; "b"; 010;', 'var { ...let } = x;',
  'x = a => { }\n(b)', 'new.target;', '() => new.target;', 'function* g() { x = () => yield; }', 'async function f() { function g() { var await; } }', 'x = { get a() {}, set a([b]) {} };', 'x, () => 1;', 'x = (1, a => a), () => 2;', 'const f = () => {}\n[...x].b;',
  'for (;;) { if (x) continue\ny[1] = 2 }', 'class A { #b = class {}; c() { return new this.#b(); } }',
];
var bad = [
  'v\\u0061r a;', 'var v\\u0061r;', 'cl\\u0061ss A {}', '({ cl\\u0061ss });', 'thr\\u006fw: ;', '-1 ** 2;', 'typeof a ** 2;', 'a || b ?? c;', 'a ?? b && c;', 'a?.b = 1;', 'a?.b.c = 1;', 'a?.b++;', '[a?.b] = c;',
  'a?.`b`;', 'f`a` = 1;', '() => {} = 1;', '() => {} || 1;', 'a || () => {};', '[...a, b] = c;', '[...a,] = c;', '({ ...a, b } = c);', '({ ...{ a } } = c);', '({ a = 1 });', 'f({ a = 1 });', '({ a }) = 1;', '[(a = 1).b, a + b] = c;',
  '({ __proto__: 1, __proto__: 2 });', '({ get a(b) {} });', '({ set a() {} });', '({ set a(...b) {} });', '({ *a: 1 });', '({ async a: 1 });', '({ async\na() {} });', 'class A { st\\u0061tic a() {} }',
  '"use strict"; 010;', '"use strict"; 08;', '"use strict"; "\\01";', '"use strict"; "\\8";', '"\\01"; "use strict";', '"a"; "use strict"; with (a) {}', 'function f() { "use strict"; 010; }', 'class A { a() { 010; } }',
  '"use strict"; [eval] = a;', '"use strict"; ({ a: arguments } = b);', '"use strict"; eval ||= 1;', '"use strict"; for (eval of a) ;', '"use strict"; for ([arguments] in a) ;', '"use strict"; let = 1;',
  'function* g() { var yield; }', 'function* g() { yi\\u0065ld; }', 'function* g(a = yield) {}', 'x = function* yield() {};', 'async function f() { var await; }', 'async function f(await) {}', 'async (a = await 1) => a;', 'x = async function await() {};',
  'a\n=> 1;', '()\n=> {};', 'async ()\n=> {};', 'switch (a) { default: default: }', 'if (a) b: function c() {}', 'a: a: ;', 'for (let of a) ;', 'for (async of a) ;', 'for (a of b, c) ;', 'let let = 1;', 'function* g() { function h() { yield 1; } }',
  'async function f() { function g() { await 1; } }', 'var enum;', 'n\\u0065w.target;', 'new.t\\u0061rget;', '\\u0061sync () => 1; async function\n* a( {}',
];
for (var text of ok) if (refused(text)) console.log('refused: ' + text);
for (var text of bad) if (!refused(text)) console.log('accepted: ' + text);
var x = [{}], y = {};
[{ a = 5 }] = x;
for ({ b: { c = 6 }, ...y.rest } of [{ b: {}, d: 7 }]) ;
for (y.e of [1, 2]) ;
for (y.k in { p: 1 }) ;
console.log(a, c, y.rest.d, y.e, y.k);
var made = () => { }
(function () { console.log('ran', typeof made); })();
console.log((function () { 'a'; 'use strict'; return this; })() === undefined, (function () { ('use strict'); return this; })() === globalThis, (function () { 'use\u0020strict'; return this; })() === undefined, (function () { 'us\x65 strict'; return this; })() === globalThis);
console.log(eval("('use strict')"), new new (function A() { return function B() { this.b = 1; }; })()().b);
outer: for (var i = 0; i < 2; i++) { for (;;) { break
outer } }
console.log(i);
