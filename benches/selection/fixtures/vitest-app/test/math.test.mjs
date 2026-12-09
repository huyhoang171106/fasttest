import { describe, it, expect } from 'vitest';
import { add, mul } from '../src/math.mjs';

describe('math', () => {
  it('adds', () => {
    expect(add(1, 2)).toBe(3);
  });

  it('multiplies', () => {
    expect(mul(3, 4)).toBe(12);
  });

  it('add zero is identity', () => {
    expect(add(5, 0)).toBe(5);
  });
});
