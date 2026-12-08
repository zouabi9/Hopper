// Renders assets/icon/*.svg masters to PNGs with headless Chromium (Playwright).
// Usage: node scripts/icons/render.cjs   (then: python3 scripts/icons/pack.py)
const { chromium } = require('playwright');
const { readFileSync, mkdirSync } = require('node:fs');
const { join } = require('node:path');

const root = join(__dirname, '..', '..');
const icon = join(root, 'assets', 'icon');

// [master svg, output dir, sizes]
const jobs = [
  ['hopper.svg', 'png', [16, 24, 32, 48, 64, 128, 256, 512, 1024]],
  ['hopper-macos.svg', 'macos', [16, 32, 64, 128, 256, 512, 1024]],
  ['hopper-ios.svg', 'ios', [1024]],
];

(async () => {
const browser = await chromium.launch();
const page = await browser.newPage();
for (const [svgName, outDir, sizes] of jobs) {
  const svg = readFileSync(join(icon, svgName), 'utf8');
  mkdirSync(join(icon, outDir), { recursive: true });
  for (const size of sizes) {
    await page.setViewportSize({ width: size, height: size });
    const sized = svg.replace('width="1024" height="1024"', `width="${size}" height="${size}"`);
    await page.setContent(`<html><body style="margin:0;background:transparent">${sized}</body></html>`);
    const out = join(icon, outDir, `hopper-${size}.png`);
    await page.locator('svg').screenshot({ path: out, omitBackground: outDir !== 'ios' });
    console.log(out);
  }
}
await browser.close();
})();
