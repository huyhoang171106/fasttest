import { describe, it, expect } from 'vitest';
import { sub, neg } from '../src/sub.mjs';

describe('sub-1', () => {
  it('subtracts', () => {
    expect(sub(5, 3)).toBe(2);
  });

  it('negates', () => {
    expect(neg(4)).toBe(-4);
  });
});
