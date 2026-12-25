// Each PAD becomes a comment long enough for the function around it to wait for its first call.
function check(name, got, expected) { if (String(got) !== expected) console.log(name, String(got)); }

function shared() { PAD
  let n = 0;
  const add = by => { PAD n += by; return n; };
  function read() { PAD return n; }
  return { add, read, get twice() { PAD return n * 2; } };
}
const one = shared(), two = shared();
one.add(2); two.add(5); one.add(1);
check('shared', [one.read(), two.read(), one.twice], '3,5,6');

function loops() { PAD
  const made = [];
  for (let i = 0; i < 3; i++) { let x = i * 10; { let x = i; made.push(() => { PAD return x + i; }); } made.push(function () { PAD return x++; }); }
  return made.map(f => f()).concat(made.map(f => f())).join();
}
check('loops', loops(), '0,0,2,10,4,20,0,1,2,11,4,21');

function kinds() { PAD
  const own = this === undefined ? 'none' : typeof this;
  const arrow = () => { PAD return [arguments.length, new.target === undefined, own]; };
  return arrow();
}
check('kinds', kinds.call({}, 1, 2), '2,true,object');
check('kinds new', new (function K() { PAD this.is = (() => { PAD return new.target === K; })(); })().is, 'true');

function* count(from, to = from + 2) { PAD for (let i = from; i < to; i++) yield () => { PAD return i; }; }
check('generator', [...count(4)].map(f => f()), '4,5');

const named = function fact(n) { PAD return n < 2 ? 1 : n * fact(n - 1); };
check('named', [named(5), named.name, named.length], '120,fact,1');
function again(n) { PAD return n ? again(n - 1) + 1 : 0; }
check('declared', again(4), '4');
const before = again; again = null;
check('declared is the variable', (() => { try { return before(2); } catch (e) { return e.name; } })(), 'TypeError');

function outer({ a, b: [c] }, ...rest) { PAD
  const inner = (d = a + c, { e } = { e: rest.length }) => { PAD return [a, c, d, e, inner.length].join(); };
  return inner();
}
check('patterns', outer({ a: 1, b: [2] }, 7, 8), '1,2,3,2,0');

function shadows(x) { PAD
  function f() { PAD var r = [typeof x]; { let x = 1; r.push(x); } try { throw 3; } catch (x) { r.push(x); } return r.concat(x).join(); var y; }
  return f();
}
check('shadows', shadows('o'), 'string,1,3,o');

function tied(v) { PAD
  const e = s => { PAD return eval(s); };
  class A { #p = v; get p() { PAD return this.#p; } static s = () => { PAD return v; }; }
  class B extends A { get p() { PAD return super.p + 1; } }
  return [e('v + 1'), new A().p, new B().p, A.s()].join();
}
check('tied', tied(1), '2,1,2,1');
function scoped(o) { PAD with (o) { return (function () { PAD return inside; })(); } }
check('with', scoped({ inside: 6 }), '6');

function tokens(a, g) { PAD const f = () => { PAD return `${a / 2 / g}${/[/]}\/x/g.test('/}/x')}` + `${`n${(() => { PAD return a; })()}`}`; }; return f(); }
check('tokens', tokens(8, 2), '2truen8');
function odd() { PAD var yield_ = 1, await = 2, of = 3; const f = () => { PAD let sum = 0; for (of of [1, 2]) sum += of + await; return sum; }; return f(); }
check('names', odd(), '7');

function strict() { 'use strict'; PAD return function () { PAD return this === undefined; }; }
check('strict', [strict()(), (function () { PAD return this === undefined; })()], 'true,false');
check('text', shared.toString().startsWith('function shared() {') && String(one.add).startsWith('by => {') && String(one.add).endsWith('return n; }'), 'true');
check('no constructor', (() => { try { new one.add(); } catch (e) { return e.name; } })(), 'TypeError');
check('prototype', [typeof one.read.prototype, typeof one.add.prototype], 'object,undefined');

function where() { PAD
  function thrower() { PAD
    throw new Error('here');
  }
  try { thrower(); } catch (e) { return /thrower.*?:(\d+):/.exec(e.stack.replace(/\n/g, ' '))?.[1] ?? e.stack; }
}
const line = where();
check('line', /^\d+$/.test(line), 'true');

(async () => { const wait = async v => { PAD await null; return (() => { PAD return v; })(); }; check('async', await wait(9), '9'); console.log('end', line); })();
