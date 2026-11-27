import { defineConfig, minimal2023Preset } from '@vite-pwa/assets-generator/config';

// Generates the PNG icons iOS needs (it ignores SVG for Home Screen icons).
// Regenerate after changing public/icon.svg:  npm run icons
export default defineConfig({
  headLinkOptions: { preset: '2023' },
  preset: {
    ...minimal2023Preset,
    maskable: { ...minimal2023Preset.maskable, padding: 0, resizeOptions: { background: '#04060c' } },
    apple: { ...minimal2023Preset.apple, padding: 0, resizeOptions: { background: '#04060c' } },
  },
  images: ['public/icon.svg'],
});
