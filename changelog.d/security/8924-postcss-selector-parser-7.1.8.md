Raised the docs site's `postcss-selector-parser` override to 7.1.8 or newer, which closes GHSA-67xj-gfww-g738 (moderate): parsing a crafted selector could exhaust the CPU.
  Only the docs build uses it, through the Tailwind typography plugin (#8924) (@houko)
