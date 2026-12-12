# Non-Goals

Features intentionally left out of RoGrid (and why), so contributors and agents do not re-propose them without a strong new reason.

- **Built-in endpoint rate limiting:** Real game limits are usually conditional (buffs, VIP perks, weapon stats, cooldown resets, custom buckets). Composable `checks` already handle both gameplay cooldowns and flood caps cleanly in normal Luau without turning RoGrid into a rate-limit DSL.
- **Runtime plugin registries and external `@rogrid/*` package registries:** Bundled `@rogrid/*` submodules are a small, static, compiler-verified, tree-shaken set of thin first-party utilities and adapters (client boot coordination, UI, and DataStore glue) that compile cleanly into standalone `rogrid eject` output. Third-party libraries already live in Pesde and Wally (`@packages/*` and `@serverpackages/*`); adding a runtime plugin loader or external `@rogrid/*` registry would break static realm checks, complicate `rogrid eject`, and duplicate existing Roblox package managers.
