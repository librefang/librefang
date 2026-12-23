Moved the dashboard's remaining parse5 7.3.0 to 8.1.1, which closes GHSA-wp8c-jm64-5g84 (CVE-2026-133245, high): malformed surrogate pairs in the input can crash the parser.
  It came in through `rehype-katex`, and refreshing `hast-util-from-html` to 2.1.0 is enough to drop it, so no override is needed.
  Browser builds of that chain use the native `DOMParser` instead of parse5, so this mainly clears the dependency audit rather than a known exposure in the shipped UI (#8924) (@houko)
