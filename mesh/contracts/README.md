# Mesh contracts

Solidity sources used by the Xavier mesh. Two independent Foundry projects:

| Project | Sources | Purpose |
| --- | --- | --- |
| `mesh/contracts` | `contracts/MarketSettlement.sol` | Marketplace escrow, settlement and Merkle root anchoring (MKT-21) |
| `mesh/governance` | `contracts/XavierDAO.sol` | On-chain DAO used by the optional `dao-evm` Rust client (ADR-014) |

The Rust side that talks to these contracts lives in `src/mesh/governance/` and is
behind the `dao-evm` feature; see `.github/workflows/dao-evm-check.yml`.

## Pinned toolchain

Both `foundry.toml` files pin the compiler **and** the EVM target:

```toml
solc_version = "0.8.20"
evm_version = "shanghai"
```

`shanghai` is the newest EVM version **solc 0.8.20 can emit**. It is also the
version solc 0.8.20 defaults to, so the pin does not change today's bytecode —
it only removes the dependency on a toolchain default.

Why an explicit pin matters here: Foundry's own default target moves with the
release (`forge 1.7.1` resolves to `osaka`). When that default is newer than the
pinned compiler supports, the build does not fail — it silently falls back to
what solc can emit. The effective target then depends on a combination of the
forge version, the solc version and that fallback rule, which is exactly the
kind of drift a release build should not inherit.

Choose a different value deliberately: `paris` drops `PUSH0`, `cancun` and above
are rejected by solc 0.8.20 (`Invalid option for --evm-version: cancun`). Moving
the target requires bumping `solc_version` first.

## Build and test

```bash
export PATH="$HOME/.foundry/bin:$PATH"

cd mesh/contracts   && forge build && forge test
cd mesh/governance  && forge build && forge test
```

Build output (`out/`) and the Foundry cache are git-ignored and are not release
artifacts.

## Verifying the pin took effect

`forge config` shows the resolved value, and every artifact records the target
itself:

```bash
cd mesh/contracts && forge config | grep -E '^(solc|evm_version)'

python3 - <<'EOF'
import json, glob
for p in glob.glob('out/*.sol/*.json'):
    d = json.load(open(p))
    md = d.get('metadata')
    if isinstance(md, str):
        md = json.loads(md)
    print(p, (md or {}).get('settings', {}).get('evmVersion'))
EOF
```

Check both `foundry.toml` files after touching a build profile. Note that with
`solc_version` pinned, `forge build --evm-version <x>` was observed to be
ignored by forge 1.7.1 (the artifact still reported the profile value); the pin
has to live in `foundry.toml` to be the one that is actually used.

## Release packaging

Contract sources are **not** packaged into release artifacts: `.github/workflows/release.yml`
builds and archives only the Rust binaries, desktop packages and the headless
server packages. To keep it that way, the release workflow asserts before
publishing that every Foundry project declares `evm_version` and that no
compiled contract build (`mesh/**/out/`) is tracked in the repository.
