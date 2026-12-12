# Third-party notices — revision desktop

The desktop application embeds the same single-page UI as the web build. That
page inlines the vendored **highlight.js 11.11.1** "common" bundle
(`src/hljs.ts`), used for syntax highlighting in diffs.

## highlight.js

- Version: 11.11.1 (common language bundle, minified UMD)
- Source: https://cdn.jsdelivr.net/npm/@highlightjs/cdn-assets@11.11.1/highlight.min.js
- License: BSD-3-Clause, Copyright (c) 2006-2024 Josh Goebel and contributors
- Full license: https://github.com/highlightjs/highlight.js/blob/main/LICENSE

BSD-3-Clause requires the copyright notice, the conditions and the disclaimer to
accompany a binary distribution, so the licence text is reproduced in full
below rather than linked.

```text
BSD 3-Clause License

Copyright (c) 2006, Ivan Sagalaev.
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

* Redistributions of source code must retain the above copyright notice, this
  list of conditions and the following disclaimer.

* Redistributions in binary form must reproduce the above copyright notice,
  this list of conditions and the following disclaimer in the documentation
  and/or other materials provided with the distribution.

* Neither the name of the copyright holder nor the names of its
  contributors may be used to endorse or promote products derived from
  this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

The bundle stays inlined: the UI makes no CDN request and has no runtime npm
dependency.

## Tauri and Rust dependencies

The desktop shell links Tauri 2, `tauri-plugin-dialog`,
`tauri-plugin-single-instance`, and the crates pulled in by `revision-core` /
`revision-api` (serde, tokio, thiserror, regex, axum, …). Their license
inventory is generated from `Cargo.lock` as a release task; it is not
claimed here until that audit has actually run.

`revision` itself is MIT. The repository `LICENSE` is declared in
`bundle.resources` (`tauri.conf.json`) and ships inside the app as
`Contents/Resources/LICENSE`, so a distributed binary carries both notices.
