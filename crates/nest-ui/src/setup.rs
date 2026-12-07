//! Setup detection (S-M3): `detect(facts) -> SetupState` from probe facts
//! (LaunchDaemon plist, Rayfish.app present, socket owner, `Status` result,
//! arch). Pure; table-tested for every "already installed" case of the plan.
