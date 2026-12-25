// Calls, constructions and loops over iterators, cold and hot; calls.txt is what they give elsewhere.
const out = [];
const say = (...a) => out.push(a.map(String).join(' '));
function loose(a, b) { arguments[0] = 9; return [this === globalThis, a, b, arguments.length, typeof arguments.callee].join() }
function strict(a) { 'use strict'; let t; try { arguments.callee; t = 'read' } catch (e) { t = e.name } return [this, a, arguments.length, t].join() }
function* gen(...r) { yield* r }
async function later(x) { return x }
class A { constructor(x) { this.x = x; this.t = new.target.name } static make(...a) { return new this(...a) } }
class B extends A { constructor() { super(...arguments); this.y = 1 } get z() { return super.w } }
class C extends A { constructor() { return { own: true } } }
function F() { return 5 }
function G() { return [1] }
function hot(i) {
  const r = [];
  r.push(loose.call(null, i, 2), loose.apply(undefined, [i]), loose.apply(null, null), loose.call(), strict.call(3, i), strict.apply('s', [i, 2, 3]));
  r.push([...gen.call(null, 1, 2)].join(), later.call(null, 1) instanceof Promise, [].slice.call([1, 2, 3], 1).join(), Math.max.apply(null, [1, 5, 3]), Object.prototype.hasOwnProperty.call({ a: 1 }, 'a'));
  r.push(Function.prototype.call.call(loose, 1, i), Function.prototype.apply.call(loose, null, [i, 4]), (function () { return loose.apply(this, arguments) })(i, 7, 8));
  r.push(loose.apply(null, { length: 2, 0: 'a', 1: 'b' }), loose.apply(null, [, 1]));
  const b = new B(i), c = new C, f = new F, g = new G;
  r.push(b.x, b.t, b.y, b.z, b instanceof A, c.own, c instanceof C, f instanceof F, g instanceof G, Array.isArray(g), A.make(3).t, B.make(3).x);
  for (const bad of [() => new (() => 1), () => new later(1), () => strict.apply(null, 5), () => ({}).x.call(1), () => (void 0).call(), () => 'abc'.repeat(-1), () => null.get(1), () => new Map().get.call({}, 1), () => 1 instanceof 5]) {
    try { r.push('no ' + bad()) } catch (e) { r.push(e.constructor.name) }
  }
  r.push(typeof i, typeof undefined, typeof null, typeof loose, typeof Symbol(), typeof 1n, typeof {}, typeof 'a' === 'string', typeof Map);
  const o = { get [Symbol.hasInstance]() { return v => v === 1 } };
  if (i > 900) r.push(1 instanceof o, 2 instanceof o, Object.defineProperty(function () { }, Symbol.hasInstance, { value: () => true }) && 1);
  return r.join('|');
}
function loops(i) {
  const r = [];
  const a = [1, 2, 3]; for (const x of a) { if (x === 2) a.push(4); r.push(x) }
  for (const x of [1, , 3]) r.push(x);
  const m = new Map([[1, 'a'], [2, 'b'], [3, 'c']]); for (const [k, v] of m) { if (k === 1) { m.delete(2); m.set(4, 'd') } r.push(k + v) }
  const s = new Set([1, 2]); for (const v of s) { r.push(v); if (v < 5) s.add(v + 2) }
  for (const [k, v] of ['x', 'y'].entries()) r.push(k + v);
  for (const k of ['x', 'y'].keys()) r.push(k);
  for (const c of 'añ😀') r.push(c);
  for (const v of gen(1, 2)) r.push(v);
  let closed = 0; const it = { [Symbol.iterator]() { return { n: 0, next() { return { value: this.n++, done: false } }, return() { closed++; return {} } } } };
  for (const v of it) if (v > 2) break;
  outer: for (const v of it) for (const w of it) { if (v > 1) break outer; if (w > 1) continue outer }
  r.push(closed);
  return r.join();
}
function endless(it) { let n = 0; for (const v of it) if (++n > 3) break; return n }
function patched() {
  const r = [], proto = Object.getPrototypeOf([][Symbol.iterator]()), next = proto.next;
  proto.next = function () { const s = next.call(this); if (!s.done) s.value *= 10; return s };
  for (const x of [1, 2]) r.push(x);
  proto.next = next; for (const x of [1, 2]) r.push(x);
  const own = [5, 6][Symbol.iterator](); own.next = () => ({ done: true }); for (const x of own) r.push(x);
  const half = [7, 8, 9][Symbol.iterator](); half.next(); for (const x of half) { r.push(x); break } r.push(half.next().value);
  const get = Map.prototype.get; Map.prototype.get = () => 'mine'; const q = new Map([[1, 2]]); r.push(q.get(1)); Map.prototype.get = get; r.push(q.get(1));
  class M extends Map { get(k) { return 'sub' + super.get(k) } } r.push(new M([[1, 2]]).get(1)); q.get = () => 'own'; r.push(q.get(1));
  return r.join();
}
function tables() {
  const m = new Map, o = {}, r = [];
  for (let i = 0; i < 300; i++) { m.set(i, i); m.set('k' + i, i); m.set(i / 3, -i) }
  for (let i = 0; i < 300; i += 2) { m.delete(i); m.delete('k' + i) }
  m.set(NaN, 'nan').set(-0, 'zero').set(o, 'o').set(undefined, 'u').set(null, 'n').set(true, 't').set(1n, 'big');
  r.push(m.size, m.get(NaN), m.get(0), Object.is([...m.keys()].find(k => k === 0), 0), m.get(o), m.get({}), m.get(undefined), m.get(null), m.get(true), m.get(1n), m.get(1), m.has('1'), m.get('k299'), m.has('k298'));
  const w = new WeakMap([[o, 1]]); r.push(w.get(o), w.has({})); const s = new Set('hello'); r.push([...s].join(''), s.delete('l'), s.has('l'), s.size);
  const q = new Map; for (let i = 0; i < 2000; i++) { q.set(i, i); if (i > 10) q.delete(q.keys().next().value) } r.push(q.size, q.keys().next().value);
  m.clear(); r.push(m.size, m.get(1), [...m].length);
  return r.join();
}
function callbacks() {
  const r = [], a = [1, 2, 3, 4];
  a.forEach((x, i) => { if (i === 0) a.pop(); r.push(x) });
  r.push([1, , 3].map(x => x * 2).length, 1 in [1, , 3].map(x => x), [3, 1, 2].sort((x, y) => x - y), [1, 2, 3].findLast(x => x < 3), [1, 2, 3].findIndex(x => x > 5), [1, 2, 3].reduceRight((p, c) => p + '-' + c), [1, 2].some(x => x > 1), [].every(x => 0));
  return r.join();
}
function main() {
  const seen = new Set;
  for (let i = 0; i < 1000; i++) { seen.add(hot(i).replaceAll(String(i), '#')); if (i % 10 === 0) { seen.add(loops(i)); seen.add(callbacks()) } }
  for (const line of [...seen].slice(-4)) say(line);
  say(seen.size, patched(), tables());
  let depth = 0; const down = () => { depth++; down.call() }; try { down() } catch (e) { say(e.name, depth > 100) }
  console.log(out.join('\n'));
}
main();
