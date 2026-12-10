# 原生 UI 字体

- `InterVariable.ttf`：由 `src/assets/fonts/inter-latin-wght.woff2` 用 fontTools 转换，
  保留 SIL Open Font License（`OFL.txt`）。用于拉丁字形，三平台一致。
- `NotoSansSC-Subset.ttf`：Noto Sans SC 变量字体子集，字符集来自
  `src-tauri/i18n/catalog.json` 与原生窗口骨架文案，保留 SIL OFL
  （`NotoSansSC-OFL.txt`）。
- `NotoSansSC-Subset.ttf` 由 Google Fonts 的 `NotoSansSC[wght].ttf` 生成：

  ```sh
  python3 -m fontTools.subset NotoSansSC.ttf \
    --text-file=<catalog 与骨架文案字符集> \
    --output-file=NotoSansSC-Subset.ttf \
    --layout-features='kern,liga,clig,calt' \
    --name-IDs='*' --name-legacy --name-languages='*' \
    --recommended-glyphs --no-hinting
  ```

i18n catalog 增加新字符时重新生成子集；`fonts::tests::bundled_cjk_covers_every_catalog_character`
会列出缺失字形。需要更广的中文覆盖时，可设置 `CROPMARK_CJK_FONT` 指向系统
`.ttf`/`.otf`/`.ttc`（face index 0）。
