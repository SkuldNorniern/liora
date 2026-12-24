// Protocol checks that pages (core-js among them) run before trusting the builtins.
// Prints one line per failed check.
function t(name, check) {
  let result;
  try { result = check(); } catch (error) { result = 'threw ' + error; }
  if (result !== true) console.log(name, result);
}
t('named',()=>'2015-02'.replace(/(?<y>\d+)-(?<m>\d+)/,'$<m>/$<y>')==='02/2015');
t('groups',()=>/(?<a>b)/.exec('b').groups.a==='b');
t('cjs named',()=>{var re=/./;re.exec=function(){var r=[];r.groups={a:'7'};return r};return ''.replace(re,'$<a>')==='7'});
t('$0',()=>'a'.replace(/./,'$0')==='$0');
t('sym replace',()=>/./[Symbol.replace]('a','$0')==='$0');
t('delegates',()=>{var O={};O[Symbol.replace]=()=>7;return ''.replace(O)===7});
t('exec called',()=>{var c=false,re=/a/;re.exec=function(){c=true;return null};re[Symbol.replace]('');return c});
t('exec called split',()=>{var c=false,re={};re.constructor={};re.constructor[Symbol.species]=function(){return re};re.flags='';re[Symbol.split]=/./[Symbol.split];re.exec=function(){c=true;return null};re[Symbol.split]('');return c});
t('split keeps',()=>{var re=/(?:)/,o=re.exec;re.exec=function(){return o.apply(this,arguments)};var r='ab'.split(re);return r.length===2&&r[0]==='a'});
t('test exec',()=>{var c=false,re=/[ac]/;re.exec=function(){c=true;return /./.exec.apply(this,arguments)};return re.test('abc')===true&&c});
t('lastIndex',()=>{var a=/a/,b=/b*/g;a.exec('a');b.exec('a');return a.lastIndex===0&&b.lastIndex===0});
t('npcg',()=>/()??/.exec('')[1]===undefined);
t('sticky',()=>{var r=RegExp('a','y');r.lastIndex=2;return r.exec('abcd')===null});
t('dotAll',()=>{var r=RegExp('.','s');return r.dotAll&&r.test('\n')&&r.flags==='s'});
t('ncg',()=>{var r=RegExp('(?<a>b)','g');return r.exec('b').groups.a==='b'&&'b'.replace(r,'$<a>c')==='bc'});
t('toString gen',()=>RegExp.prototype.toString.call({source:'/a/',flags:'b'})==='//a//b');
t('toString name',()=>RegExp.prototype.toString.name==='toString');
t('flags order',()=>{var c='',o={};for(var [k,v] of Object.entries({hasIndices:'d',global:'g',ignoreCase:'i',multiline:'m',dotAll:'s',unicode:'u',unicodeSets:'v',sticky:'y'})){((k,v)=>Object.defineProperty(o,k,{get(){c+=v;return true}}))(k,v)}var r=Object.getOwnPropertyDescriptor(RegExp.prototype,'flags').get.call(o);return r===c&&c==='dgimsuvy'||r+' '+c});
t('re ctor',()=>{var a=/a/g;a[Symbol.match]=false;return RegExp(a)!=a&&RegExp(/a/g)=='/a/g'&&String(RegExp(a,'i'))==='/a/i'});
t('missed sticky',()=>RegExp('a','y').sticky===true);
t('match sym',()=>{var O={};O[Symbol.match]=()=>7;return ''.match(O)===7});
t('matchAll',()=>[...'a1b2'.matchAll(/\d/g)].length===2);
t('toStr tag',()=>{var o={};o[Symbol.toStringTag]='z';return String(o)==='[object z]'});
t('species',()=>RegExp[Symbol.species]===RegExp);
t('fn name',()=>/./[Symbol.replace].name==='[Symbol.replace]'&&''.replace.length===2);
t('trim',()=>'\u200b\u0085\u180e'.trim()==='\u200b\u0085\u180e'&&''.trim.name==='trim');
t('sort',()=>{var a=[3,1,2];a.sort(undefined);return a[0]===1});
t('sort null',()=>{try{[1,2].sort(null);return false}catch(e){return true}});
t('errcause',()=>new Error('a',{cause:7}).cause===7);
t('symdesc',()=>Symbol('x').description==='x'&&Symbol().description===undefined);
t('promise',()=>{var p=Promise.resolve(1),F=function(e){e(function(){},function(){})};(p.constructor={})[Symbol.species]=F;return p.then(function(){}) instanceof F});
t('concat spread',()=>{var a=[];a[Symbol.isConcatSpreadable]=false;return a.concat()[0]===a});
t('arr species',()=>{var a=[],c=a.constructor={};c[Symbol.species]=function(){return{foo:1}};return a.map(Boolean).foo===1});
t('args ts',()=>{return Object.prototype.toString.call(function(){return arguments}())==='[object Arguments]'});
t('parseInt',()=>parseInt('\u180e08')!==8&&parseInt('0x16')===22);
class X extends Array {}
t('array subclass', () => { const x = X.from([1, 2]); return [x, x.map(a => a), x.filter(a => a), x.slice(), x.concat(), X.of(1)].every(v => v instanceof X && Array.isArray(v)); });
class P extends Promise {}
t('promise subclass', () => [P.resolve(1), P.all([]), P.race([]), P.any([1]), P.reject(1).catch(() => 1), new P(r => r()).then(), new P(r => r()).finally()].every(p => p instanceof P));
t('replaceAll without g', () => { try { 'a'.replaceAll(/a/, 'b'); } catch (error) { return error instanceof TypeError; } });
let seen = 0;
class R extends RegExp { exec(text) { seen++; return super.exec(text); } }
t('regexp subclass', () => 'aXbXc'.split(new R('X')).join() === 'a,b,c' && 'aa'.replace(new R('a', 'g'), 'b') === 'bb' && seen > 4);
t('splice species', () => { const x = X.from([1, 2, 3, 4]); const cut = x.splice(1, 2, 'n'); return cut instanceof X && cut.join() === '2,3' && x.join() === '1,n,4'; });
t('groups template', () => { const re = /(?<y>\d)-(\d)/; re.own = 1; return '1-2'.replace(re, "$<y>$2$1$&$$$'$`$3") === '1211-2$$3'; });
t('constructors', () => {
  const news = f => { try { Reflect.construct(Object, [], f); return 1; } catch (error) { return 0; } };
  return [() => 1, { m() {} }.m, [].map, Math.cos, async function () {}, X, Proxy, function () {}, Map].map(news).join('') === '000001111'
    && typeof Proxy === 'function' && (() => 1).prototype === undefined;
});
t('nothing enumerable on constructors', () => {
  const found = [];
  for (const f of [TypeError, Promise, Map, Set, Array, Object, Symbol, RegExp, Function, Date, String, Number, Uint8Array, Proxy])
    for (const key in f) found.push(f.name + '.' + key);
  return found.join() || true;
});
t('spread calls', () => {
  let made = 0;
  const f = () => { made++; return { n: 2, g(...a) { return this.n + a.length; } }; };
  const key = 'g', none = undefined;
  return f()[key](...[1, 2]) === 4 && f().g(...new Set([1])) === 3 && none?.g(...[1]) === undefined && f()?.g(...[1]) === 3 && made === 3;
});
t('patterns before later defaults', () => ((({ a }, b = a[1].length) => b)({ a: [0, 'xyz'] })) === 3);
class Up { m(a) { return this.n + '/' + a; } get q() { return this.n + 'q'; } set w(v) { this._w = v; } static s() { return this.k; } }
class Down extends Up {
  constructor() { super(); this.n = 'd'; }
  all() { super.w = 5; super.z = 7; [super.arr] = [9]; return [super['m'](1), super.q, super['q'], this._w, this.z, Up.prototype.z, (() => super.m(2))(), super.m(...[3]), this.arr].join(); }
  static all() { return super.s() + typeof super['s']; }
}
Down.k = 'k';
t('super in classes', () => new Down().all() === 'd/1,dq,dq,5,7,,d/2,d/3,9' && Down.all() === 'kfunction');
t('super without a parent', () => new class { v() { return super.toString === Object.prototype.toString; } }().v() && class { static f() { return super.call === Function.prototype.call; } }.f());
const topLevel = { __proto__: { x() { return 'p' + this.k; } }, k: 3, x() { return super.x() + '!'; }, get z() { return super.x(); } };
t('super in literals', () => {
  const made = [], classes = [];
  for (let i = 0; i < 3; i++) {
    made.push({ __proto__: { x() { return i; } }, x() { return super.x() * 10; } });
    classes.push(class extends class { x() { return i; } } { x() { return super.x() + 1; } });
  }
  return topLevel.x() === 'p3!' && topLevel.z === 'p3' && made.map(o => o.x()).join() === '0,10,20' && classes.map(C => new C().x()).join() === '1,2,3';
});
t('proxy traps see symbols', () => { const s = Symbol.for('q'); const p = new Proxy({}, { get: (o, k) => k === s, has: (o, k) => k === s, set: (o, k) => (seen = k, true) }); p[s] = 1; return p[s] && s in p && seen === s; });
t('proxied arrays', () => {
  const log = [];
  const watched = target => new Proxy(target, {
    get(o, k) { log.push(String(k)); return Reflect.get(o, k); },
    set(o, k, v) { log.push('=' + String(k)); o[k] = v; return true; },
  });
  const p = watched([3, 1, 2]);
  p.push(5); p.sort(); p.shift();
  const [first, ...others] = p;
  return Array.isArray(p) && first === 2 && others.join() === '3,5' && [...p].join() === '2,3,5' && [0].concat(p).length === 4 && p.map(v => v * 2).join() === '4,6,10'
    && log.includes('=3') && log.includes('shift') && JSON.stringify({ p }) === '{"p":[2,3,5]}' && Object.prototype.toString.call(p) === '[object Array]';
});
t('proxied objects', () => {
  const p = new Proxy({ a: 1, b: 2 }, { get: (o, k) => typeof k === 'string' && o[k] ? o[k] * 10 : o[k], ownKeys: o => Reflect.ownKeys(o).concat('c') });
  const { a, ...rest } = p;
  return Object.keys(p).join() === 'a,b' && JSON.stringify({ ...p }) === '{"a":10,"b":20}' && a === 10 && rest.b === 20 && JSON.stringify(Object.assign({}, p)) === '{"a":10,"b":20}'
    && JSON.stringify(p) === '{"a":10,"b":20}' && Object.entries(p).length === 2;
});
t('static fields run after every method exists', () => class C { static A = C.make(2); static make(n) { return n + C.#one(); } static #one() { return 1; } }.A === 3);
t('typed array indices', () => { const u = new Uint8Array(3); return 0 in u && !(5 in u) && Reflect.has(u, 1) && Array.prototype.map.call(u, v => v + 1).join() === '1,1,1'; });
t('operand errors', () => {
  const refused = f => { try { f(); return 0; } catch (error) { return error instanceof TypeError ? 1 : 2; } };
  const s = Symbol(), n = 5n, odd = { valueOf() { return s; } };
  return [() => +s, () => -s, () => s * 2, () => s + '', () => +n, () => n + 1, () => n >>> 1n, () => s < 1, () => +odd, () => n * odd, () => -n, () => n + '', () => n < 6].map(refused).join('') === '1111111111000'
    && -n === -5n && Object.is(-0, 0 * -1) && -'3' === -3 && +'4' === 4 && -[] === 0;
});
t('array callbacks see changes', () => {
  const a = [1, 2, 3, 4], visited = [];
  a.forEach(v => { visited.push(v); if (v === 1) a.pop(); if (v === 2) a[2] = 9; });
  return visited.join() === '1,2,9' && [1, 2, 3].filter((v, i, all) => (all[i] = 0, true)).join() === '1,2,3' && [1, 2, 3].reduce((sum, v, i, all) => (all.length = 2, sum + v)) === 3;
});
t('lastIndexOf from an index', () => [1, 2, 3].lastIndexOf(3, 2) === 2 && [1, 2, 3].lastIndexOf(3, 1) === -1 && [1, 2, 3].lastIndexOf(1, -3) === 0 && [1].lastIndexOf(1, NaN) === 0);
t('strings count UTF-16 units', () => '한'.padStart(3, 'ab') === 'ab한' && '한글'.startsWith('글', 1) && '한글'.endsWith('한', 1) && String.fromCharCode(0xD83D, 0xDE00) === '😀' && '한글'.includes('글', 1)
  && 'abc'.at(-1) === 'c' && '😀a'.indexOf('a') === 2 && 'aXbX'.lastIndexOf('X', 2) === 1 && 'abc'.lastIndexOf('c', -5) === -1 && '한글'.split('').join('-') === '한-글' && 'a,b'.split(',', 1).join() === 'a');
t('for in', () => {
  const r = [], see = (v, change) => { for (const k in v) { r.push(k); if (change) change(v); } };
  see(Object.create({ a: 1, b: 2 }, { c: { value: 3, enumerable: true }, b: { value: 1 } })); see(null); see('ab'); see([, 1]);
  see({ d: 1, e: 2, f: 3 }, o => delete o.e); see(new Proxy(Object.create({ g: 1 }), {})); see(new Map); see(/x/); see(new (class { m() {} })); see(new Uint8Array(1));
  return r.join() === 'c,a,0,1,1,d,f,g,0';
});
t('Object.keys has no symbols', () => Object.keys({ get [Symbol.toStringTag]() { return 1; }, [Symbol.iterator]: 1, a: 1 }).join() === 'a' && Object.keys(Array.prototype).length === 0);
t('arrays on prototype chains', () => {
  const list = [1, 2]; list.extra = 9;
  const o = Object.create(list); list.push(3);
  function G() {} G.prototype = [4];
  const g = new G; g.push(5);
  return o.length === 3 && o[2] === 3 && o.extra === 9 && o.slice(0).length === 3 && Object.getPrototypeOf(o) === list && list.isPrototypeOf(o) && o instanceof Array
    && g instanceof G && g.length === 2 && g[0] === 4 && G.prototype.length === 1 && !Array.isArray(g);
});
t('arrays take a prototype', () => {
  const seen = [], proto = Object.create(Array.prototype); proto.push = function (v) { seen.push(v); return Array.prototype.push.call(this, v); };
  const list = []; list.__proto__ = proto; list.push(4);
  return seen.join() === '4' && list.length === 1 && Object.getPrototypeOf(list) === proto && list.map(x => x * 2)[0] === 8;
});
t('static blocks see the class', () => {
  class P { static s() { return 7; } }
  class A extends P { static x = 1; static { this.q = this.x + 1; this.f = () => this; this.v = super.s(); } static w = super.s(); static { ({ e: [A.i] } = { e: [typeof this] }); } }
  return A.q === 2 && A.f() === A && A.i === 'function' && A.v === 7 && A.w === 7;
});
t('closures keep their names', () => {
  function D() { return D; }
  function F() { return () => F; }
  const G = function H() { return H; }, own = Object.getOwnPropertyDescriptor(D, 'name');
  const names = [D.name, F.name, G.name, (x => x).name, (function () { return D; }).name, D.hasOwnProperty('name'), own.value, own.enumerable, own.writable].join();
  delete F.name;
  return names === 'D,F,H,,,true,D,false,false' && F.name === '' && Object.keys(D).length === 0;
});
t('arrays convert through toString', () => {
  class A extends Array { toString() { return 'mine'; } }
  const a = new A; a.push(1);
  const self = [1]; self.push(self);
  return [String(a), a + '', `${a}`, '' + [1, [2, 3], { toString() { return 'x'; } }, null], String(self), String([Object.create(null, { toString: { value: () => 'n' } })])].join('|') === 'mine|mine|mine|1,2,3,x,|1,|n';
});
