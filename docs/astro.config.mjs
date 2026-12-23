import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';

export default defineConfig({
  site: 'https://magi8101.github.io',
  base: '/Dream',
  integrations: [
    starlight({
      title: 'DREAM',
      description:
        'One unified pure-Rust binary: Native GPUI Desktop IDE + Embedded Terminal Editor + Embeddable SDK.',
      favicon: '/favicon.svg',
      social: [
        { icon: 'github', label: 'GitHub', href: 'https://github.com/magi8101/Dream' },
      ],
      customCss: ['./src/styles/starlight-custom.css'],
      sidebar: [
        {
          label: 'Getting Started',
          items: [
            { label: 'Installation & Self-Update', slug: 'getting-started/installation' },
            { label: 'Desktop IDE vs Terminal (-nw)', slug: 'getting-started/modes' },
          ],
        },
        {
          label: 'Desktop IDE',
          items: [
            { label: 'Workbench, Shortcuts & Search', slug: 'desktop-ide/overview' },
            { label: 'Pure-Rust Readers', slug: 'desktop-ide/readers' },
            { label: 'Integrated Terminal', slug: 'desktop-ide/terminal' },
            { label: 'Large Files (>64 MiB) & Safety', slug: 'desktop-ide/large-files' },
          ],
        },
        {
          label: 'Terminal Mode',
          items: [
            { label: 'dream -nw, QEmacs & LSP', slug: 'terminal-mode/tui' },
          ],
        },
        {
          label: 'Build Your Own IDE & SDK',
          items: [
            { label: 'Build Your Own IDE on Dream', slug: 'sdk/build-your-ide' },
            { label: 'dream-sdk Quick Start & Features', slug: 'sdk/overview' },
            { label: 'Async Bridge & Zero-Polling Wakeups', slug: 'sdk/async-bridge' },
            { label: 'Workspace Trust & DreamComponent', slug: 'sdk/security-trust' },
            { label: 'Workspace Crates & Readers', slug: 'sdk/crates-reference' },
            { label: 'Rust API Reference (cargo doc)', link: '/api/dream_sdk/' },
          ],
        },
        {
          label: 'Architecture',
          items: [
            { label: 'Internals, Benchmarks & Roadmap', slug: 'architecture/internals' },
          ],
        },
      ],
    }),
  ],
});
