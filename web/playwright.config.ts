import { defineConfig } from '@playwright/test'

export default defineConfig({
  testDir: './e2e',
  timeout: 30000,
  retries: 0,
  fullyParallel: true,
  use: {
    baseURL: 'http://127.0.0.1:4174',
    trace: 'retain-on-failure',
    viewport: { width: 1280, height: 720 },
  },
  webServer: {
    // Use the checked-in public/registry.json. The production prebuild refreshes
    // it from GitHub and can hit a rate limit before any browser test runs.
    // Keep Vite in Playwright's process group for teardown under pnpm 12.
    command: 'pnpm gen-og && pnpm gen-rss && vite build && vite preview --host 127.0.0.1 --port 4174',
    port: 4174,
    reuseExistingServer: !process.env.CI,
    timeout: 180_000,
  },
})
