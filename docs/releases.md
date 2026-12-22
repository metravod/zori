# Releasing Zori

1. Update the package version in Cargo.toml and Cargo.lock. Run the Rust and web test suites.
2. Push the reviewed commit to main, then push an annotated tag matching the package version, for example `v0.1.0`.
   For a release that deserves more than an auto-generated changelog, add `docs/release-notes/<tag>.md` to that commit: the release workflow publishes it as the release body.
3. The [release workflow](../.github/workflows/release.yml) runs tests, Clippy and an echo flow on each native target. It publishes four archives and SHA256SUMS after every build passes. Linux binaries target GNU/Linux and are built on Ubuntu 22.04.
4. Once the release run is green, update the [tap](https://github.com/metravod/homebrew-tap) right away instead of waiting for its daily run: `gh workflow run update-zori.yml --repo metravod/homebrew-tap`, then `gh run watch --repo metravod/homebrew-tap`. The workflow reads the four archive digests from the GitHub release and commits the regenerated `Formula/zori.rb`. Check that the formula's URLs name the new tag. The daily run stays as a fallback.
5. Check the release from a fresh installation with `brew install metravod/tap/zori` and `zori --version`.
