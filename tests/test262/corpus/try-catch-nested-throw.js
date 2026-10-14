var caught = false; try { (function() { throw 7; })(); } catch(e) { caught = true; assert.sameValue(e, 7); } assert.sameValue(caught, true);
