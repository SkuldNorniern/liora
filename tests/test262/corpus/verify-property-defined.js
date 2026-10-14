/*---
includes: [propertyHelper.js]
---*/
assert.sameValue(typeof verifyProperty, "function");
verifyProperty({ p: 1 }, "p", {
  value: 1,
  writable: true,
  enumerable: true,
  configurable: true
});
