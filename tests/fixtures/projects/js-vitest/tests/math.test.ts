import { describe, it, expect } from 'vitest';

describe('math suite', () => {
  it('adds numbers', () => {
    expect(1 + 1).toBe(2);
  });

  it('uppercases strings', () => {
    expect('a'.toUpperCase()).toBe('A');
  });

  it.skip('skipped case', () => {
    expect(true).toBe(false);
  });
});

it('top level passes', () => {
  expect('probe'.length).toBe(5);
});
