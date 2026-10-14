var count = 0; outer: for (var i = 0; i < 3; i++) { for (var j = 0; j < 2; j++) { count++; continue outer; } } assert.sameValue(count, 3);
