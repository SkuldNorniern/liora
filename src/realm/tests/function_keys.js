// What a function has of its own is there before anything reads it.
var own = function (f) { return Object.getOwnPropertyNames(f).join('+') + (Object.hasOwn(f, 'prototype') ? ' has' : ' lacks'); };
console.log([function f() {}, () => 1, class A { static m() {} }, function* g() {}, async function h() {}, { m() {} }.m].map(own).join(', '));
var shape = function (f) { var d = Object.getOwnPropertyDescriptor(f, 'prototype'); return [d.writable, d.enumerable, d.configurable].join(); };
console.log(shape(function () {}), shape(class {}), shape(function* () {}));
// How core-js wraps Symbol: only the keys the wrapper lacks are copied.
var wrapper = function () {};
Reflect.ownKeys(Symbol).forEach(function (key) { if (!Object.prototype.hasOwnProperty.call(wrapper, key)) Object.defineProperty(wrapper, key, Object.getOwnPropertyDescriptor(Symbol, key)); });
(function () { 'use strict'; wrapper.prototype = Symbol.prototype; })();
console.log(wrapper.prototype === Symbol.prototype, wrapper.iterator === Symbol.iterator);
(function () { 'use strict'; class A {} try { A.prototype = {}; console.log('changed'); } catch (e) { console.log(e.name); } })();
