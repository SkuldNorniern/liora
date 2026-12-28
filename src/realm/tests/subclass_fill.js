class Doubled extends Map { set(k, v) { return super.set(k, v * 2); } }
class Texts extends Set { add(v) { return super.add(String(v)); } }
class Logged extends Map { set(k, v) { (this.log ??= []).push(k); return super.set(k, v); } }
console.log(new Doubled([['a', 1]]).get('a'), typeof [...new Texts([1])][0], new Logged([['x', 1], ['y', 2]]).log.join());
var made = Reflect.construct(Map, [[['b', 2]]], Doubled);
console.log(made.get('b'), made instanceof Doubled, new Map(new Map([[1, 2]]).entries()).get(1), new Map((function* () { yield [3, 4]; })()).get(3));

function plain() { return new.target === undefined; }
class A extends Map { constructor() { super(); this.ok = plain(); } }
class B extends Array { constructor() { super(); this.ok = plain(); } }
class C extends Error { constructor() { super('x'); this.ok = plain(); } }
class D extends Promise { constructor(run) { super(run); this.ok = plain(); } }
class E extends new Proxy(class { constructor() { this.made = new.target; } }, {}) {}
class Named { constructor(a) { this.a = a; this.made = new.target; } }
class G extends Named { constructor(a) { super(plain(a)); } }
class H extends Named { constructor(...a) { super(...a.map(plain)); } }
console.log(new G(1).a, new G(1).made === G, new H(1).a, new H(1).made === H);
console.log(new A().ok, new B().ok, new C().ok, new D(plain).ok, new E().made === E);

function endless(value) {
  var source = { closed: 0 };
  source[Symbol.iterator] = () => ({ next: () => ({ value, done: false }), return() { source.closed++; return {}; } });
  return source;
}
function attempt(run) { try { run(); return 'none'; } catch (e) { return e.message; } }
var set = Map.prototype.set, add = Set.prototype.add, resolve = Promise.resolve;
var source = endless([]);
Map.prototype.set = () => { throw new Error('set'); };
console.log(attempt(() => new Map(source)), source.closed);
Map.prototype.set = set;
source = endless(1);
Set.prototype.add = () => { throw new Error('add'); };
console.log(attempt(() => new Set(source)), source.closed);
Set.prototype.add = add;
source = endless({ get 0() { throw new Error('key'); } });
console.log(attempt(() => new Map(source)), source.closed);
source = endless(1);
Promise.resolve = () => { throw new Error('resolve'); };
Promise.all(source).catch((e) => console.log(e.message));
Promise.resolve = resolve;
console.log(source.closed);
