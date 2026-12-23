# 离线文字识别模型

Cropmark 在本机加载以下三个 ONNX 文件。识别字典已嵌入识别模型，安装后无需再下载语言包。引擎和打包工具使用同一份[模型清单](../src/ocr/models.rs)。

| 本地文件 | 用途 | 上游文件 |
| --- | --- | --- |
| `PP-OCRv6_det_tiny.onnx` | 定位截图中的文字区域 | [PP-OCRv6 Tiny](https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv6/det/PP-OCRv6_det_tiny.onnx) |
| `ch_PP-OCRv5_rec_mobile.onnx` | 识别简体、繁体中文和中英混排文字 | [PP-OCRv5 Mobile](https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv5/rec/ch_PP-OCRv5_rec_mobile.onnx) |
| `ch_ppocr_mobile_v2.0_cls_infer.onnx` | 逐行判断是否需要旋转 180° | [文字方向分类](https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv4/cls/ch_ppocr_mobile_v2.0_cls_mobile.onnx) |

模型来自 [PaddleOCR](https://github.com/PaddlePaddle/PaddleOCR)，ONNX 文件由 [RapidOCR](https://github.com/RapidAI/RapidOCR/blob/main/python/rapidocr/default_models.yaml) 提供。对应的 SHA-256 校验值如下。

```text
f42c0fbd294d95eac1a550e131b277dac97462c8025fa4b6c3cec1b7894bd3d5  PP-OCRv6_det_tiny.onnx
5825fc7ebf84ae7a412be049820b4d86d77620f204a041697b0494669b1742c5  ch_PP-OCRv5_rec_mobile.onnx
e47acedf663230f8863ff1ab0e64dd2d82b838fceb5957146dab185a89d6215c  ch_ppocr_mobile_v2.0_cls_infer.onnx
```

从仓库根目录运行以下测试，实际加载三个模型并核对[中文样图](../src/ocr/fixtures/chinese.png)中的四行文字。

```sh
cargo test --locked --manifest-path src-tauri/Cargo.toml -p cropmark --lib bundled_models_read_simplified_traditional_and_mixed_text_offline
```
