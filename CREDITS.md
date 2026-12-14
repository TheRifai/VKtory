# Credits

VKtory is a fork of **VIctory** (https://github.com/Marvisak/VIctory), a GPL-3.0 project by Marvis
that runs an Xbox Series title on a PC by porting its platform layer: a loader, high-level
implementations of the console's system libraries, a translator for the console's GPU shaders, and
a Direct3D 12 renderer. VKtory keeps VIctory's loader, HLE, formats and shader translator, and
replaces the renderer path with a direct Vulkan backend for Linux.

The VKtory history starts fresh; the work it is built on came from these people.

## VIctory and its community forks

- **Marvis**: author and maintainer of VIctory.
- **fxceless**: the most complete community fork of VIctory (renderer, ray tracing, texture and
  translator fixes, many of them ported here).
- **Duff**, and the authors of the D3D12-path forks this work studied and ported from: avatarmanz,
  Belobug, DexNom, Slaktarn700, Texbirds, trustno1-coder, myokex.

## Contributors to the code VKtory carries

Everyone with commits in the history this tree grew from (VIctory, its pull requests, and the forks
merged into it):

给伊莉雅补魔, Vyacheslav Venglovsky, Maraco91, Manuel Pérez, TG0000, marquezini, r4., quaternion, tedin7, ifBars, fuzeofficial, FIocker, Enzo Souza Duarte, 9hvn9yt2vk-netizen, Noname0202, Luiz Neves, LF2000 Builder, fever308, EatCodeSleep2, Tex, raffclar, jaschinski97-ops, BastienRdz, AnoHunted, 0xkn0wh3r3, Yaekai, Vanthys, spacede, Saitken91, Pedro Fortunato, nathanbzrr, Louis Faust, lameloball2813-ui, KoLolX3, Jeremy Goldberg, hophaver, Henrique Bueno, Exorion, BaggyALPHA, Andrea Casale, AlanQiang0418, ZazaJr24, warmooff-ops, Vax, Thomas Askharoun, SlopComp, slatefield, pgm1207, pes7, Omeya Sawant, oddiums, NuraadGit, Nostyxx, Nixitov, nino-exe, Mumogg, moe-miau, mgunes1311-lab, meower, Maledetto, Lyrnc, Luiz Otavio Mello de Campos, Luiz Gustavo Benicio Neves, LUIS LARIOS, lordon1a, LaunchDoesntCode, julio, itsRevela, ismailchaka1, imjustprism, heromike405-arch, HailLucifer666, Giuseppe Rainone, Fuzeofficial, fluffyflattershy-afk, F1reworks, Eduardo Bertozzi, DoubleD17, DocBlack89, divyeshganta, Diego, Devin, Deliu Alexandru-Darius, David Palacios, Dathinel, cxccxc, Codex, Carlos Sant'Anna, Calvix2k, bvtterbroot, broccolize, Bloxive, Aws, ashrafsdrop, artor410, alessiodeia, AgneyaK, Advait Palve, Abdellah K..

Contributions taken in through pull requests to VIctory after the fork point include work by
0xkn0wh3r3 (HLE async calls and task queues), Manuel Pérez (XAsync cleanup), F1reworks
(XTaskQueue ports), Mumogg (title memory range), Deliu Alexandru-Darius (cube-map denormals), and
fxceless (BC7 rotation in BCPack).

## Pieces taken from other GPL-3.0 projects

- Console-instruction race (two threads faulting on one console-only instruction):
  `crates/victory-loader/src/console_insn.rs` `replaced_already`, idea and test cases from
  ReVIctory 35c87fc by SovietBearz0r (GPL-3.0).
- Title range-allocator race fixes (`VICTORY_ALLOC_LOCK`, `crates/victory-loader/src/hooks.rs`):
  found by Lightje and DecayingEagle (VIctory-xmem issue #142); adapted from VIctory-xmem
  `range_allocator.rs` by vMohammad24 (a8df01c) and VIctory-xmem-bazzite `alloc_race.rs` by
  HioShan (d5d4534), GPL-3.0.
- In-game performance panel (`greenfield/vkback/src/overlay.rs`): the idea and what it shows, and the font
  `overlay/font.rs` (the ASCII part of its `font.rs`, unchanged), from larp ("CNF", gamingwithhomie/larp,
  018661f), GPL-3.0-or-later.
- Ray-tracing walk census (`crates/victory-shader/src/walk.rs`, `translate-dir --walks`): copied from
  takeone/VIctory-Native (ed85f16e), which ported it from notquiteog/VIctory c37fd00 + 0404f9d, GPL-3.0.
- BCPack synthetic test cases (`crates/victory-formats/tests/bcpack_goldens/`, 1,076 cases): from
  Mandy PR #2567 (GPL-3.0-or-later) by way of Darner 150de10 and Valhalla-xmem fd91917 (GPL-3.0);
  expected hashes are of the console SDK decompressor's output on synthetic inputs, no title data.
  The BC7 dictionary fix they exposed exists as VIctory-NVIDIA f9de61c5; ours was found with the
  case set.

- Junk words of placed views' descriptions (`crates/victory-gpu/src/descriptor/clean.rs`): own
  implementation, no code copied. Studied: TrinityForever15's `normal_placed` (by view dimension)
  and mavis140's `without_filler`, which measured the same growth first; both GPL-3.0. The used-word
  table was checked against larp's `normalize_placed_desc` (gamingwithhomie/larp, GPL-3.0-or-later).

- Tint lookup that never stops (`VICTORY_TINT_FIX`, `crates/victory-loader/src/title_fixes/tint.rs`): the place and
  the idea from ReVIctory `tint_lookup.rs` (40a51110, SovietBearz0r), which has it from larp #553, GPL-3.0-or-later.

- Weather schedule (`VICTORY_WEATHER_FIX`, `title_fixes/weather.rs`): adapted from VIctory-xmem `weather.rs`
  (def1129, Tim-van-Oudheusden), which follows PengVIn #1209 (5f1a28797f); first leads from sov87/larp-weather-fix
  (4a675df), GPL-3.0-or-later.

- Rain height range (`VICTORY_RAIN_RANGE`, `title_fixes/rain.rs`): adapted from larp `rainrange.rs` (gamingwithhomie)
  and Mandy `title_fixes.rs` (e620718e4), GPL-3.0.

- Frame blocks (`VICTORY_FRAME_BLOCKS`, `title_fixes/frame_blocks.rs`): the place from VIctory-xmem-bazzite (f70e028,
  HioShan), GPL-3.0; the count is ours.

- Timed pad lines in the keys file (`crates/victory-hle/src/modules/gameinput/script.rs`,
  `gameinput/mod.rs`): own implementation, no code copied. Studied: ReVIctory's step runner pad
  (`crates/victory-hle/src/bench.rs` `BenchPad`/`pad_state()`, 688d587, by zeex64) and larp's input
  script (`crates/larp-hle/src/modules/gameinput/script.rs`, 85b5b41, by gamingwithhomie), both
  GPL-3.0.

## Prior art read

shadPS4, vkd3d-proton, dxil-spirv (MIT, used as the DXIL to SPIR-V step), DXVK, Wine/Proton, XCL
(read for how the same problems are solved elsewhere; no code copied).

Copyright notices in individual files are kept as their authors wrote them. VKtory is licensed
under the GNU General Public License v3.0 (see LICENSE).
