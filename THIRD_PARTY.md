# Third-party notices

ezsnes is MIT-licensed (see `LICENSE`). Parts of it are ports of ares code,
two picture filters are ports of MIT-licensed code, and its test vectors come
from SingleStepTests. Their notices follow.

## ares

The SPC700 core (`src/spc700.rs`) and the S-DSP (`src/dsp.rs`) are ports of
the ares implementations (`ares/component/processor/spc700` and
`ares/sfc/dsp`). The PPU's Mode 7 and offset-per-tile follow ares' PPU, and
the SA-1's registers (`src/sa1.rs`) follow `ares/sfc/coprocessor/sa1`. The
SuperFX (`src/superfx.rs`) is a port of `ares/component/processor/gsu` and
`ares/sfc/coprocessor/superfx`, the CX4 (`src/cx4.rs`) of
`ares/component/processor/hg51b` and `ares/sfc/coprocessor/hitachidsp`, and the
S-DD1 (`src/sdd1.rs`) of `ares/sfc/coprocessor/sdd1`, whose unpacking goes back
to Andreas Naive's work on the format.

> Copyright (c) 2004-2025 ares team, Near et al
>
> Permission to use, copy, modify, and/or distribute this software for any
> purpose with or without fee is hereby granted, provided that the above
> copyright notice and this permission notice appear in all copies.
>
> THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
> WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
> MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
> ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
> WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
> ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
> OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.

## SingleStepTests

The CPU test vectors in `tests/data/` and the suites the `cpu_sst` and
`spc700_sst` tests read are from the SingleStepTests projects
(https://github.com/SingleStepTests/65816 and
https://github.com/SingleStepTests/spc700).

> MIT License
>
> Copyright (c) 2024 SingleStepTests
>
> Permission is hereby granted, free of charge, to any person obtaining a copy
> of this software and associated documentation files (the "Software"), to deal
> in the Software without restriction, including without limitation the rights
> to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
> copies of the Software, and to permit persons to whom the Software is
> furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in
> all copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
> IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
> FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
> AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
> LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
> OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
> THE SOFTWARE.

## AMD FidelityFX Super Resolution 1.0 (EASU and RCAS)

The `fsr` filter is a CPU port of the EASU and RCAS passes of FSR 1.0
(`ffx_fsr1.h`, https://github.com/GPUOpen-Effects/FidelityFX-FSR).

> Copyright (c) 2021 Advanced Micro Devices, Inc. All rights reserved.
>
> Permission is hereby granted, free of charge, to any person obtaining a copy
> of this software and associated documentation files (the "Software"), to deal
> in the Software without restriction, including without limitation the rights
> to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
> copies of the Software, and to permit persons to whom the Software is
> furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in
> all copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
> IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
> FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
> AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
> LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
> OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
> THE SOFTWARE.

## xBR (Hyllian)

The `xbr` filter implements Hyllian's xBR level 2 rules (as in the libretro
`xbr-lv2` shaders).

> Copyright (C) 2011-2016 Hyllian
>
> Permission is hereby granted, free of charge, to any person obtaining a copy
> of this software and associated documentation files (the "Software"), to deal
> in the Software without restriction, including without limitation the rights
> to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
> copies of the Software, and to permit persons to whom the Software is
> furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in
> all copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
> IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
> FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
> AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
> LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
> OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
> THE SOFTWARE.

## Scale2x

The `scale2x` filter implements the Scale2x/EPX rules as specified by Andrea
Mazzoleni (https://www.scale2x.it/algorithm); the algorithm itself is free to
implement. The CRT and NTSC composite filters are original to
the ez apps.

## Crates

ezsnes uses the `png` crate (MIT OR Apache-2.0), and behind `--features
window` the `minifb` crate (MIT OR Apache-2.0). Sound on Windows and Android
uses `cpal` (Apache-2.0). `Cargo.lock` pins them.
