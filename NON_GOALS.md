# Non-Goals

Features intentionally left out of RoGrid (and why), so contributors and agents do not re-propose them without a strong new reason.

- **Built-in endpoint rate limiting:** Real game limits are usually conditional (buffs, VIP perks, weapon stats, cooldown resets, custom buckets). Composable `checks` already handle both gameplay cooldowns and flood caps cleanly in normal Luau without turning RoGrid into a rate-limit DSL.
