#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#import <Vision/Vision.h>
#include <limits.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef struct CropmarkVisionSpan {
  char *text;
  double x;
  double y;
  double width;
  double height;
  float confidence;
} CropmarkVisionSpan;

typedef struct CropmarkVisionResult {
  CropmarkVisionSpan *spans;
  size_t count;
  int32_t status; // 0 = ok, 1 = unavailable, 2 = failed
  char *error;
} CropmarkVisionResult;

static char *cropmark_dup_cstr(const char *src) {
  if (src == NULL) {
    return NULL;
  }
  return strdup(src);
}

static double clamp01(double v) {
  if (v < 0.0) {
    return 0.0;
  }
  if (v > 1.0) {
    return 1.0;
  }
  return v;
}

/// 为小尺寸或窄条截图构造 2x 放大与背景色留边画布，避免 Apple Vision Accurate 检测器
/// 在低 DPI 小图（如 500×156 或单行紧裁截图）上漏检文字。返回新 CGImage（调用方负责释放），
/// 若无需预处理则返回 NULL。
static CGImageRef cropmark_prepare_small_image(
    CGImageRef source,
    const uint8_t *rgba,
    size_t w,
    size_t h,
    size_t *out_scale,
    size_t *out_pad,
    size_t *out_canvas_w,
    size_t *out_canvas_h
) {
  size_t scale = 1;
  size_t pad = 0;
  if ((w < 640 || h < 320) && w * 2 <= 4096 && h * 2 <= 4096) {
    scale = 2;
  }
  if (w < 240 || h < 200) {
    pad = 32;
  }
  if (scale == 1 && pad == 0) {
    *out_scale = 1;
    *out_pad = 0;
    *out_canvas_w = w;
    *out_canvas_h = h;
    return NULL;
  }

  size_t scaled_w = w * scale;
  size_t scaled_h = h * scale;
  size_t canvas_w = scaled_w + pad * 2;
  size_t canvas_h = scaled_h + pad * 2;

  CGColorSpaceRef cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
  if (cs == NULL) {
    cs = CGColorSpaceCreateDeviceRGB();
  }
  if (cs == NULL) {
    return NULL;
  }

  CGBitmapInfo bitmap_info =
      (CGBitmapInfo)kCGBitmapByteOrder32Big | (CGBitmapInfo)kCGImageAlphaPremultipliedLast;
  CGContextRef ctx = CGBitmapContextCreate(
      NULL,
      canvas_w,
      canvas_h,
      8,
      canvas_w * 4,
      cs,
      bitmap_info
  );
  CGColorSpaceRelease(cs);
  if (ctx == NULL) {
    return NULL;
  }

  // 使用原图左上角像素作为留边背景色，避免深色/浅色主题截图四周产生突兀边框。
  CGFloat bg_r = (CGFloat)rgba[0] / 255.0;
  CGFloat bg_g = (CGFloat)rgba[1] / 255.0;
  CGFloat bg_b = (CGFloat)rgba[2] / 255.0;
  CGContextSetRGBFillColor(ctx, bg_r, bg_g, bg_b, 1.0);
  CGContextFillRect(ctx, CGRectMake(0, 0, (CGFloat)canvas_w, (CGFloat)canvas_h));
  CGContextSetInterpolationQuality(ctx, kCGInterpolationHigh);
  CGContextDrawImage(
      ctx,
      CGRectMake((CGFloat)pad, (CGFloat)pad, (CGFloat)scaled_w, (CGFloat)scaled_h),
      source
  );

  CGImageRef prepared = CGBitmapContextCreateImage(ctx);
  CGContextRelease(ctx);
  if (prepared == NULL) {
    return NULL;
  }
  *out_scale = scale;
  *out_pad = pad;
  *out_canvas_w = canvas_w;
  *out_canvas_h = canvas_h;
  return prepared;
}

int32_t cropmark_vision_is_available(void) {
  @autoreleasepool {
    if (@available(macOS 10.15, *)) {
      return [VNRecognizeTextRequest class] != nil ? 1 : 0;
    }
    return 0;
  }
}

void cropmark_vision_free_result(CropmarkVisionResult result) {
  if (result.spans != NULL) {
    for (size_t i = 0; i < result.count; i++) {
      free(result.spans[i].text);
    }
    free(result.spans);
  }
  free(result.error);
}

CropmarkVisionResult cropmark_vision_recognize_rgba(
    const uint8_t *rgba,
    uint32_t width,
    uint32_t height
) {
  CropmarkVisionResult out = {NULL, 0, 2, NULL};
  if (rgba == NULL || width == 0 || height == 0) {
    out.error = cropmark_dup_cstr("invalid RGBA frame dimensions");
    return out;
  }

  @autoreleasepool {
    @try {
      if (@available(macOS 10.15, *)) {
        size_t w = (size_t)width;
        size_t h = (size_t)height;
        if (w > SIZE_MAX / 4) {
          out.error = cropmark_dup_cstr("image row stride overflow");
          return out;
        }
        size_t bytes_per_row = w * 4;
        if (h > SIZE_MAX / bytes_per_row) {
          out.error = cropmark_dup_cstr("image buffer size overflow");
          return out;
        }
        size_t byte_count = bytes_per_row * h;
        if (byte_count > (size_t)LONG_MAX) {
          out.error = cropmark_dup_cstr("image buffer exceeds CFIndex");
          return out;
        }

        CFDataRef data = CFDataCreate(kCFAllocatorDefault, rgba, (CFIndex)byte_count);
        if (data == NULL) {
          out.error = cropmark_dup_cstr("failed to allocate CFData for image");
          return out;
        }
        CGDataProviderRef provider = CGDataProviderCreateWithCFData(data);
        CFRelease(data);
        if (provider == NULL) {
          out.error = cropmark_dup_cstr("failed to create CGDataProvider");
          return out;
        }

        CGColorSpaceRef color_space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        if (color_space == NULL) {
          color_space = CGColorSpaceCreateDeviceRGB();
        }
        if (color_space == NULL) {
          CGDataProviderRelease(provider);
          out.error = cropmark_dup_cstr("failed to create CGColorSpace");
          return out;
        }

        CGBitmapInfo bitmap_info =
            (CGBitmapInfo)kCGBitmapByteOrder32Big | (CGBitmapInfo)kCGImageAlphaLast;
        CGImageRef raw_image = CGImageCreate(
            w,
            h,
            8,
            32,
            bytes_per_row,
            color_space,
            bitmap_info,
            provider,
            NULL,
            false,
            kCGRenderingIntentDefault
        );
        CGColorSpaceRelease(color_space);
        CGDataProviderRelease(provider);
        if (raw_image == NULL) {
          out.error = cropmark_dup_cstr("failed to create CGImage");
          return out;
        }

        size_t prep_scale = 1;
        size_t prep_pad = 0;
        size_t canvas_w = w;
        size_t canvas_h = h;
        CGImageRef prepared = cropmark_prepare_small_image(
            raw_image,
            rgba,
            w,
            h,
            &prep_scale,
            &prep_pad,
            &canvas_w,
            &canvas_h
        );
        CGImageRef target_image = prepared != NULL ? prepared : raw_image;

        VNRecognizeTextRequest *request = [[VNRecognizeTextRequest alloc] init];
        request.recognitionLevel = VNRequestTextRecognitionLevelAccurate;
        request.usesLanguageCorrection = YES;
        if (@available(macOS 13.0, *)) {
          request.automaticallyDetectsLanguage = YES;
        }
        request.recognitionLanguages = @[ @"zh-Hans", @"zh-Hant", @"en-US" ];

        VNImageRequestHandler *handler =
            [[VNImageRequestHandler alloc] initWithCGImage:target_image options:@{}];
        NSError *error = nil;
        BOOL ok = [handler performRequests:@[ request ] error:&error];
        if (prepared != NULL) {
          CGImageRelease(prepared);
        }
        CGImageRelease(raw_image);

        if (!ok || error != nil) {
          const char *msg =
              error != nil ? error.localizedDescription.UTF8String : "Vision OCR request failed";
          out.status = 2;
          out.error = cropmark_dup_cstr(msg);
          return out;
        }

        NSArray<VNRecognizedTextObservation *> *observations = request.results;
        size_t total = observations != nil ? (size_t)observations.count : 0;
        if (total == 0) {
          out.status = 0;
          out.spans = NULL;
          out.count = 0;
          return out;
        }

        CropmarkVisionSpan *spans =
            (CropmarkVisionSpan *)calloc(total, sizeof(CropmarkVisionSpan));
        if (spans == NULL) {
          out.status = 2;
          out.error = cropmark_dup_cstr("out of memory allocating vision spans");
          return out;
        }

        NSCharacterSet *whitespace = [NSCharacterSet whitespaceAndNewlineCharacterSet];
        double scaled_w = (double)(w * prep_scale);
        double scaled_h = (double)(h * prep_scale);
        double pad_d = (double)prep_pad;
        double cw_d = (double)canvas_w;
        double ch_d = (double)canvas_h;

        size_t written = 0;
        for (VNRecognizedTextObservation *obs in observations) {
          NSArray<VNRecognizedText *> *candidates = [obs topCandidates:1];
          if (candidates.count == 0) {
            continue;
          }
          VNRecognizedText *top = candidates[0];
          NSString *trimmed = [top.string stringByTrimmingCharactersInSet:whitespace];
          if (trimmed.length == 0) {
            continue;
          }
          const char *utf8 = trimmed.UTF8String;
          if (utf8 == NULL || utf8[0] == '\0') {
            continue;
          }
          char *copied = strdup(utf8);
          if (copied == NULL) {
            continue;
          }
          CGRect box = obs.boundingBox;
          double nx0 = ((double)box.origin.x * cw_d - pad_d) / scaled_w;
          double ny0 = ((double)box.origin.y * ch_d - pad_d) / scaled_h;
          double nx1 = (((double)box.origin.x + (double)box.size.width) * cw_d - pad_d) / scaled_w;
          double ny1 = (((double)box.origin.y + (double)box.size.height) * ch_d - pad_d) / scaled_h;
          double cx0 = clamp01(nx0);
          double cy0 = clamp01(ny0);
          double cx1 = clamp01(nx1);
          double cy1 = clamp01(ny1);
          if (cx1 <= cx0 || cy1 <= cy0) {
            free(copied);
            continue;
          }
          spans[written].text = copied;
          spans[written].x = cx0;
          spans[written].y = cy0;
          spans[written].width = cx1 - cx0;
          spans[written].height = cy1 - cy0;
          spans[written].confidence = top.confidence;
          written++;
        }

        if (written == 0) {
          free(spans);
          out.spans = NULL;
          out.count = 0;
        } else {
          out.spans = spans;
          out.count = written;
        }
        out.status = 0;
        return out;
      } else {
        out.status = 1;
        out.error = cropmark_dup_cstr("macOS 10.15+ required for Apple Vision");
        return out;
      }
    } @catch (NSException *exception) {
      const char *reason = exception.reason != nil ? exception.reason.UTF8String
                                                   : "Objective-C exception in Vision OCR";
      out.status = 2;
      out.error = cropmark_dup_cstr(reason);
      return out;
    }
  }
}
