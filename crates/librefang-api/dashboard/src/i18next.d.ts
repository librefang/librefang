import "i18next";

// i18next 27 turns on `strictInterpolationChecks` by default, which makes `TFunction<"translation">` incompatible with the plain `(key, opts) => string` shapes that `t` is passed into across the dashboard.
// This is the v27 migration guide's opt-out, restoring the v26 typing.
declare module "i18next" {
  interface CustomTypeOptions {
    strictInterpolationChecks: false;
  }
}
