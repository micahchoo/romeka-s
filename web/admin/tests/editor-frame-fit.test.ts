import { describe, expect, it } from 'vitest';

import { DEVICES, fitFrame } from '../src/pages/sites/editor/frameFit';

describe('fitFrame', () => {
  it('offers Fit first, as the default, then the three fixed devices', () => {
    expect(DEVICES.map((device) => device.width)).toEqual(['fit', 1280, 768, 390]);
  });

  it.each([
    ['lays a desktop page out at 1280 px and shrinks it into a narrow panel', 1280, 320, { width: 1280, height: 2400, scale: 0.25, left: 0 }],
    ['never enlarges a device narrower than the panel, and centres it', 390, 800, { width: 390, height: 600, scale: 1, left: 205 }],
    ['lays a narrow panel out at a desktop width under Fit, scaled down', 'fit', 256, { width: 1024, height: 2400, scale: 0.25, left: 0 }],
    ['lays a wide panel out at the panel width itself under Fit, at full scale', 'fit', 1100, { width: 1100, height: 600, scale: 1, left: 0 }],
  ] as const)('%s', (_case, device, panel, frame) => {
    expect(fitFrame(device, { width: panel, height: 600 })).toEqual(frame);
  });
});
