# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.7.1](https://github.com/andreiltd/componentize-qjs/compare/v0.7.0...v0.7.1) - 2026-12-28

### Bug Fixes

- run promise jobs after synchronous exports ([#141](https://github.com/andreiltd/componentize-qjs/pull/141))
- *(deps)* update rust dependencies to v52 ([#119](https://github.com/andreiltd/componentize-qjs/pull/119))

### Miscellaneous

- *(deps)* lock file maintenance ([#140](https://github.com/andreiltd/componentize-qjs/pull/140))
- bump transient deps ([#138](https://github.com/andreiltd/componentize-qjs/pull/138))

## [0.7.0](https://github.com/andreiltd/componentize-qjs/compare/v0.6.2...v0.7.0) - 2026-12-21

### Bug Fixes

- allow forwarding WIT streams across exports ([#131](https://github.com/andreiltd/componentize-qjs/pull/131))
- handle numeric aliases in WIT streams ([#128](https://github.com/andreiltd/componentize-qjs/pull/128))

### Features

- add an opt-in cooperative WASIp3 runtime ([#132](https://github.com/andreiltd/componentize-qjs/pull/132))
- [**breaking**] add native console support backed by WASI stdio ([#130](https://github.com/andreiltd/componentize-qjs/pull/130))
- [**breaking**] target wasip3 by default ([#129](https://github.com/andreiltd/componentize-qjs/pull/129))
- [**breaking**] make WIT futures directly awaitable ([#127](https://github.com/andreiltd/componentize-qjs/pull/127))
- [**breaking**] lift numeric wit lists as typed arrays ([#126](https://github.com/andreiltd/componentize-qjs/pull/126))

### Miscellaneous

- bump wasmtime ([#125](https://github.com/andreiltd/componentize-qjs/pull/125))
- *(deps)* update dependency node to v26 ([#118](https://github.com/andreiltd/componentize-qjs/pull/118))

### Refactoring

- *(runtime)* use std::thread for cooperative workers ([#133](https://github.com/andreiltd/componentize-qjs/pull/133))

## [0.6.2](https://github.com/andreiltd/componentize-qjs/compare/v0.6.1...v0.6.2) - 2026-12-10

### Bug Fixes

- keep sync export borrows alive through result lowering ([#122](https://github.com/andreiltd/componentize-qjs/pull/122))
- release a sync export's borrows before it returns ([#121](https://github.com/andreiltd/componentize-qjs/pull/121))
- *(deps)* update github ci dependencies ([#117](https://github.com/andreiltd/componentize-qjs/pull/117))
- *(deps)* update rust dependencies ([#115](https://github.com/andreiltd/componentize-qjs/pull/115))

### Miscellaneous

- *(deps)* update npm dependencies ([#116](https://github.com/andreiltd/componentize-qjs/pull/116))
- *(deps)* update dtolnay/rust-toolchain digest to 3900882 ([#114](https://github.com/andreiltd/componentize-qjs/pull/114))

## [0.6.1](https://github.com/andreiltd/componentize-qjs/compare/v0.6.0...v0.6.1) - 2026-11-26

### Bug Fixes

- lift and lower a u32 from 2^31 up as itself ([#113](https://github.com/andreiltd/componentize-qjs/pull/113))
- allow manual cli release dispatch
- use macos-15 runners

## [0.6.0](https://github.com/andreiltd/componentize-qjs/compare/v0.5.0...v0.6.0) - 2026-11-04

### Bug Fixes

- [**breaking**] lift options as jco does ([#109](https://github.com/andreiltd/componentize-qjs/pull/109))
- *(deps)* update rust crate wasi-preview1-component-adapter-provider to v50 ([#108](https://github.com/andreiltd/componentize-qjs/pull/108))
- use correct handle for resources ([#105](https://github.com/andreiltd/componentize-qjs/pull/105))

## [0.5.0](https://github.com/andreiltd/componentize-qjs/compare/v0.4.5...v0.5.0) - 2026-10-22

### Bug Fixes

- *(deps)* update rust dependencies ([#97](https://github.com/andreiltd/componentize-qjs/pull/97))
- *(deps)* update github ci dependencies ([#96](https://github.com/andreiltd/componentize-qjs/pull/96))
- *(runtime)* preserve async export task ownership ([#90](https://github.com/andreiltd/componentize-qjs/pull/90))
- support async import cancellation and larger snapshots ([#91](https://github.com/andreiltd/componentize-qjs/pull/91))
- rerun build only if prebuilts actually changed ([#93](https://github.com/andreiltd/componentize-qjs/pull/93))
- [**breaking**] `u64` and `s64` narrowing ([#87](https://github.com/andreiltd/componentize-qjs/pull/87))

### Miscellaneous

- *(deps)* update dependency vitest to v5 ([#99](https://github.com/andreiltd/componentize-qjs/pull/99))
- *(deps)* update npm dependencies ([#98](https://github.com/andreiltd/componentize-qjs/pull/98))
- *(deps)* update dtolnay/rust-toolchain digest to b725eda ([#95](https://github.com/andreiltd/componentize-qjs/pull/95))
- bump wasmitme to v50.0.0 ([#94](https://github.com/andreiltd/componentize-qjs/pull/94))

### Performance

- reduce generated component size ([#92](https://github.com/andreiltd/componentize-qjs/pull/92))

### Refactoring

- *(runtime)* move call and resource lifecycle to their own modules ([#100](https://github.com/andreiltd/componentize-qjs/pull/100))
- simplify runtime internals and artifact builds ([#85](https://github.com/andreiltd/componentize-qjs/pull/85))

## [0.4.5](https://github.com/andreiltd/componentize-qjs/compare/v0.4.4...v0.4.5) - 2026-09-16

### Bug Fixes

- *(runtime)* correct resource ownership and async lifecycles ([#82](https://github.com/andreiltd/componentize-qjs/pull/82))

### Features

- optimize ci times ([#84](https://github.com/andreiltd/componentize-qjs/pull/84))

## [0.4.4](https://github.com/andreiltd/componentize-qjs/compare/v0.4.3...v0.4.4) - 2026-09-01

### Bug Fixes

- *(deps)* update rust dependencies ([#79](https://github.com/andreiltd/componentize-qjs/pull/79))
- support exported resource methods with arguments ([#76](https://github.com/andreiltd/componentize-qjs/pull/76))
- *(deps)* update rust dependencies ([#73](https://github.com/andreiltd/componentize-qjs/pull/73))

### Features

- support async exported resource methods ([#77](https://github.com/andreiltd/componentize-qjs/pull/77))

### Miscellaneous

- *(deps)* update cargo-bins/cargo-binstall action to v1.22.0 ([#80](https://github.com/andreiltd/componentize-qjs/pull/80))
- *(deps)* update dependency vitest to v4.1.11 ([#78](https://github.com/andreiltd/componentize-qjs/pull/78))
- *(deps)* update dependency @napi-rs/cli to v3.8.6 ([#74](https://github.com/andreiltd/componentize-qjs/pull/74))
- *(deps)* update github ci dependencies ([#72](https://github.com/andreiltd/componentize-qjs/pull/72))
- *(deps)* update dtolnay/rust-toolchain digest to 4360b52 ([#71](https://github.com/andreiltd/componentize-qjs/pull/71))

## [0.4.3](https://github.com/andreiltd/componentize-qjs/compare/v0.4.2...v0.4.3) - 2026-07-25

### Bug Fixes

- *(deps)* update rust dependencies to v47 ([#67](https://github.com/andreiltd/componentize-qjs/pull/67))
- *(deps)* update rust dependencies ([#65](https://github.com/andreiltd/componentize-qjs/pull/65))

### Features

- support async iterables for component streams ([#69](https://github.com/andreiltd/componentize-qjs/pull/69))

### Miscellaneous

- *(deps)* update actions/setup-node action to v7 ([#66](https://github.com/andreiltd/componentize-qjs/pull/66))
- *(deps)* update npm dependencies ([#64](https://github.com/andreiltd/componentize-qjs/pull/64))
- *(deps)* update github ci dependencies ([#63](https://github.com/andreiltd/componentize-qjs/pull/63))
- *(deps)* update dtolnay/rust-toolchain digest to 4cda84d ([#62](https://github.com/andreiltd/componentize-qjs/pull/62))

### Refactoring

- simplify and harden runtime internals ([#70](https://github.com/andreiltd/componentize-qjs/pull/70))

## [0.4.2](https://github.com/andreiltd/componentize-qjs/compare/v0.4.1...v0.4.2) - 2026-07-03

### Bug Fixes

- *(deps)* update rust dependencies ([#60](https://github.com/andreiltd/componentize-qjs/pull/60))
- *(deps)* update rust dependencies ([#52](https://github.com/andreiltd/componentize-qjs/pull/52))

### Miscellaneous

- *(deps)* update actions/cache action to v6 ([#61](https://github.com/andreiltd/componentize-qjs/pull/61))
- *(deps)* update github ci dependencies ([#59](https://github.com/andreiltd/componentize-qjs/pull/59))
- *(deps)* update dtolnay/rust-toolchain digest to 4be7066 ([#58](https://github.com/andreiltd/componentize-qjs/pull/58))
- bump wasmtime to v46.0.1 ([#57](https://github.com/andreiltd/componentize-qjs/pull/57))
- bump wasmtime ([#56](https://github.com/andreiltd/componentize-qjs/pull/56))
- *(deps)* update github ci dependencies to v7 ([#53](https://github.com/andreiltd/componentize-qjs/pull/53))
- *(deps)* update github ci dependencies ([#51](https://github.com/andreiltd/componentize-qjs/pull/51))

## [0.4.1](https://github.com/andreiltd/componentize-qjs/compare/v0.4.0...v0.4.1) - 2026-06-18

### Features

- move oxc_resolver to host side ([#49](https://github.com/andreiltd/componentize-qjs/pull/49))

## [0.4.0](https://github.com/andreiltd/componentize-qjs/compare/v0.3.0...v0.4.0) - 2026-06-16

### Bug Fixes

- allow unknown imports during wizening ([#48](https://github.com/andreiltd/componentize-qjs/pull/48))
- *(deps)* update rust dependencies ([#43](https://github.com/andreiltd/componentize-qjs/pull/43))
- transfer owned WIT u8/s8 raw lists directly into TypedArray ([#46](https://github.com/andreiltd/componentize-qjs/pull/46))
- preserve `this` binding when slicing ([#40](https://github.com/andreiltd/componentize-qjs/pull/40))
- harden publish workflow

### Features

- [**breaking**] align top-level WIT result bindings with js throw semantics ([#47](https://github.com/andreiltd/componentize-qjs/pull/47))
- add build time module resolver ([#45](https://github.com/andreiltd/componentize-qjs/pull/45))
- [**breaking**] align bindings with jco ([#41](https://github.com/andreiltd/componentize-qjs/pull/41))

### Miscellaneous

- *(deps)* update github ci dependencies ([#44](https://github.com/andreiltd/componentize-qjs/pull/44))
- *(deps)* update npm dependencies ([#42](https://github.com/andreiltd/componentize-qjs/pull/42))

## [0.3.0](https://github.com/andreiltd/componentize-qjs/compare/v0.2.2...v0.3.0) - 2026-06-09

### Bug Fixes

- *(deps)* update rust dependencies to v45 ([#35](https://github.com/andreiltd/componentize-qjs/pull/35))
- *(deps)* update rust dependencies ([#34](https://github.com/andreiltd/componentize-qjs/pull/34))
- address regression in 1.96 toolchain ([#36](https://github.com/andreiltd/componentize-qjs/pull/36))
- *(ci)* do not persist credentials ([#30](https://github.com/andreiltd/componentize-qjs/pull/30))

### Features

- cache runtime builds ([#38](https://github.com/andreiltd/componentize-qjs/pull/38))
- publish runtime built without async component model ([#37](https://github.com/andreiltd/componentize-qjs/pull/37))

### Miscellaneous

- *(deps)* update npm dependencies ([#33](https://github.com/andreiltd/componentize-qjs/pull/33))
- *(deps)* update github ci dependencies ([#32](https://github.com/andreiltd/componentize-qjs/pull/32))

## [0.2.2](https://github.com/andreiltd/componentize-qjs/compare/v0.2.1...v0.2.2) - 2026-05-27

### Bug Fixes

- add cargo binstall metadata ([#29](https://github.com/andreiltd/componentize-qjs/pull/29))
- accept typed arrays in writable.write() ([#28](https://github.com/andreiltd/componentize-qjs/pull/28))
- *(deps)* update rust dependencies ([#27](https://github.com/andreiltd/componentize-qjs/pull/27))
- *(deps)* update rust dependencies ([#25](https://github.com/andreiltd/componentize-qjs/pull/25))

### Miscellaneous

- *(deps)* update github ci dependencies ([#24](https://github.com/andreiltd/componentize-qjs/pull/24))
- *(deps)* update dependency vitest to v4.1.6 ([#23](https://github.com/andreiltd/componentize-qjs/pull/23))

## [0.2.1](https://github.com/andreiltd/componentize-qjs/compare/v0.2.0...v0.2.1) - 2026-05-12

### Features

- allow runtime builds without async support ([#19](https://github.com/andreiltd/componentize-qjs/pull/19))

### Miscellaneous

- *(ci)* enable trusted publishing ([#22](https://github.com/andreiltd/componentize-qjs/pull/22))
- bump binaryen and wasi-sdk ([#20](https://github.com/andreiltd/componentize-qjs/pull/20))

## [0.2.0](https://github.com/andreiltd/componentize-qjs/compare/v0.1.0...v0.2.0) - 2026-05-05

### Bug Fixes

- *(ci)* fix release workflow permissions ([#17](https://github.com/andreiltd/componentize-qjs/pull/17))
- *(deps)* update rust dependencies ([#9](https://github.com/andreiltd/componentize-qjs/pull/9))
- *(deps)* update rust dependencies to v44 ([#14](https://github.com/andreiltd/componentize-qjs/pull/14))
- *(ci)* pin actions ([#6](https://github.com/andreiltd/componentize-qjs/pull/6))
- *(ci)* wire release asset publishing through release-plz ([#4](https://github.com/andreiltd/componentize-qjs/pull/4))

### Features

- add runtime optimized for size ([#15](https://github.com/andreiltd/componentize-qjs/pull/15))
- switch from JS script to ES modules ([#8](https://github.com/andreiltd/componentize-qjs/pull/8))

### Miscellaneous

- *(ci)* add npm publish job ([#16](https://github.com/andreiltd/componentize-qjs/pull/16))
- *(deps)* update dependency @napi-rs/cli to v3.6.2 ([#10](https://github.com/andreiltd/componentize-qjs/pull/10))
- *(deps)* update dependency node to v24 ([#12](https://github.com/andreiltd/componentize-qjs/pull/12))
- *(deps)* update github ci dependencies ([#11](https://github.com/andreiltd/componentize-qjs/pull/11))
- *(deps)* update dependency vitest to v4 ([#13](https://github.com/andreiltd/componentize-qjs/pull/13))
- *(ci)* add renovate bot config ([#7](https://github.com/andreiltd/componentize-qjs/pull/7))
