Sign the Android APK that is attached to releases.
  It was published as `app-universal-release-unsigned.apk`, and Android refuses to install an unsigned package, so nobody could install the app from a release.
  The release job now signs and verifies the APK, attaches it as `librefang-android-arm64.apk`, and no longer publishes an unsigned one (#8954) (@houko)
