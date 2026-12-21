#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <CoreGraphics/CoreGraphics.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <dispatch/dispatch.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

// ADR-17:SCK 回调等待上限。超时返回可读错误,不永久挂起。
#define CROPMARK_SCK_WAIT_SECONDS 10

typedef struct CropmarkSckResult {
  uint8_t *rgba;
  uint32_t width;
  uint32_t height;
  double scale;
  char *error;
  int32_t kind;
} CropmarkSckResult;

typedef struct CropmarkSckMonitor {
  uint32_t display_id;
  int32_t logical_x;
  int32_t logical_y;
  uint32_t logical_w;
  uint32_t logical_h;
  int32_t cg_x;
  int32_t cg_y;
  int32_t physical_x;
  int32_t physical_y;
  uint32_t physical_w;
  uint32_t physical_h;
  double scale;
} CropmarkSckMonitor;

typedef struct CropmarkSckWindow {
  uint32_t window_id;
  uint32_t pid;
  uint32_t display_id;
  int32_t display_index;
  int32_t x;
  int32_t y;
  uint32_t width;
  uint32_t height;
  double logical_x;
  double logical_y;
  double logical_w;
  double logical_h;
  double scale;
  char app_name[256];
  char title[512];
  char monitor_label[128];
} CropmarkSckWindow;

typedef struct CropmarkSckDisplay {
  int32_t x;
  int32_t y;
  uint32_t w;
  uint32_t h;
  double scale;
} CropmarkSckDisplay;

// 每次异步 SCK 等待独立持有的状态令牌，消除全局共享超时放弃标志的并发竞态：
// 0 = 等待中，1 = 回调已完成写入，2 = 调用方已超时放弃。
@interface CropmarkWaitToken : NSObject {
@public
  atomic_int state;
}
@end

@implementation CropmarkWaitToken
- (instancetype)init {
  self = [super init];
  if (self) {
    atomic_init(&state, 0);
  }
  return self;
}
@end

static void cropmark_set_error(CropmarkSckResult *out, int32_t kind, const char *msg) {
  out->kind = kind;
  out->error = msg ? strdup(msg) : NULL;
}

// 阶段日志与 SCK 等待都受 CROPMARK_CAPTURE_TIMING 门控(ADR-17):
// 日志足以区分"未进壳/权限挂起/SCK 回调不触发"。
static bool cropmark_timing_enabled(void) {
  return getenv("CROPMARK_CAPTURE_TIMING") != NULL;
}

static dispatch_time_t cropmark_wait_deadline(void) {
  return dispatch_time(DISPATCH_TIME_NOW, (int64_t)CROPMARK_SCK_WAIT_SECONDS * NSEC_PER_SEC);
}

static void cropmark_copy_nsstring(NSString *str, char *dst, size_t cap) {
  if (!dst || cap == 0) {
    return;
  }
  dst[0] = '\0';
  if (!str || str.length == 0) {
    return;
  }
  const char *utf8 = str.UTF8String;
  if (utf8) {
    strncpy(dst, utf8, cap - 1);
    dst[cap - 1] = '\0';
  }
}

static void cropmark_copy_cfstring(CFTypeRef value, char *buffer, size_t cap) {
  if (!buffer || cap == 0) {
    return;
  }
  buffer[0] = '\0';
  if (!value || CFGetTypeID(value) != CFStringGetTypeID()) {
    return;
  }
  if (!CFStringGetCString((CFStringRef)value, buffer, (CFIndex)cap, kCFStringEncodingUTF8)) {
    buffer[0] = '\0';
  }
}

static int32_t cropmark_cf_int_value(CFTypeRef value, int32_t fallback) {
  if (!value) {
    return fallback;
  }
  if (CFGetTypeID(value) == CFBooleanGetTypeID()) {
    return CFBooleanGetValue((CFBooleanRef)value) ? 1 : 0;
  }
  if (CFGetTypeID(value) != CFNumberGetTypeID()) {
    return fallback;
  }
  int32_t result = fallback;
  if (!CFNumberGetValue((CFNumberRef)value, kCFNumberIntType, &result)) {
    return fallback;
  }
  return result;
}

static double cropmark_cf_double_value(CFTypeRef value, double fallback) {
  if (!value || CFGetTypeID(value) != CFNumberGetTypeID()) {
    return fallback;
  }
  double result = fallback;
  if (!CFNumberGetValue((CFNumberRef)value, kCFNumberDoubleType, &result)) {
    return fallback;
  }
  return result;
}

static bool cropmark_cstr_has_non_whitespace(const char *str) {
  if (!str) {
    return false;
  }
  for (const unsigned char *p = (const unsigned char *)str; *p != '\0'; p++) {
    if (*p != ' ' && *p != '\t' && *p != '\r' && *p != '\n') {
      return true;
    }
  }
  return false;
}

// 未授权后同一进程内不再走 getShareableContent，避免热键连按反复弹 TCC。
static atomic_int g_sck_content_denied = 0;

// 权限请求每进程只发起一次(CGRequest 的弹窗系统也只在首次出现)。
static atomic_int g_sck_permission_requested = 0;

static void cropmark_mark_shareable_content_denied(void) {
  atomic_store(&g_sck_content_denied, 1);
}

static bool cropmark_shareable_content_denied(void) {
  return atomic_load(&g_sck_content_denied) != 0;
}

static int cropmark_classify_error(NSError *error) {
  if (!error) {
    return 2;
  }
  NSString *domain = error.domain ?: @"";
  NSString *desc = error.localizedDescription ?: @"";
  if ([domain localizedCaseInsensitiveContainsString:@"tcc"] ||
      [desc localizedCaseInsensitiveContainsString:@"tcc"] ||
      [desc localizedCaseInsensitiveContainsString:@"permission"] ||
      [desc localizedCaseInsensitiveContainsString:@"denied"] ||
      [desc localizedCaseInsensitiveContainsString:@"not authorized"] ||
      error.code == -3801 || error.code == -3802) {
    cropmark_mark_shareable_content_denied();
    return 1;
  }
  return 2;
}

// 权限请求的限界派发:CGRequestScreenCaptureAccess 自身立即返回(弹窗由系统进程
// 展示),这里只对"主队列何时执行请求块"设上限,避免主线程被占用时永久挂起。
static bool cropmark_request_permission_bounded(void) {
  if (atomic_exchange(&g_sck_permission_requested, 1) != 0) {
    return false;
  }
  void (^request)(void) = ^{
    (void)CGRequestScreenCaptureAccess();
  };
  if ([NSThread isMainThread]) {
    request();
    return true;
  }
  dispatch_semaphore_t sema = dispatch_semaphore_create(0);
  dispatch_async(dispatch_get_main_queue(), ^{
    request();
    dispatch_semaphore_signal(sema);
  });
  if (dispatch_semaphore_wait(sema, cropmark_wait_deadline()) != 0) {
    if (cropmark_timing_enabled()) {
      fprintf(stderr, "Cropmark macos sck: permission request dispatch timeout after %ds\n",
              CROPMARK_SCK_WAIT_SECONDS);
    }
    return false;
  }
  return true;
}

// ScreenCaptureKit 的 getShareableContent 在 TCC 未真正绑定时每次都会弹系统授权。
// 先用 CGPreflight 判断；未授权时每进程只请求一次，避免热键连弹。
static int32_t cropmark_sck_ensure_permission(void) {
  if (cropmark_shareable_content_denied()) {
    return 1;
  }
  if (CGPreflightScreenCaptureAccess()) {
    return 0;
  }
  if (cropmark_timing_enabled()) {
    fprintf(stderr, "Cropmark macos sck: permission preflight denied, requesting access\n");
  }
  (void)cropmark_request_permission_bounded();
  if (CGPreflightScreenCaptureAccess()) {
    return 0;
  }
  if (cropmark_timing_enabled()) {
    fprintf(stderr, "Cropmark macos sck: permission still denied after request\n");
  }
  cropmark_mark_shareable_content_denied();
  return 1;
}

// 权限状态(R23):0 已授权;1 未授权且本进程尚未请求(首次会弹系统授权);
// 2 未授权且已请求过(不会再弹窗,需到系统设置开启后重启)。
int32_t cropmark_sck_permission_state(void) {
  if (CGPreflightScreenCaptureAccess()) {
    return 0;
  }
  return atomic_load(&g_sck_permission_requested) != 0 ? 2 : 1;
}

// CoreGraphics 位图上下文仅支持预乘 Alpha；还原为 straight-alpha RGBA8，
// 防止带半透明柔和投影与抗锯齿圆角的透明 PNG 在下游编码或展示时边缘发黑。
static void cropmark_unpremultiply_rgba(uint8_t *rgba, size_t pixel_count) {
  for (size_t i = 0; i < pixel_count; i++) {
    uint8_t *px = rgba + i * 4;
    uint8_t a = px[3];
    if (a == 0) {
      px[0] = 0;
      px[1] = 0;
      px[2] = 0;
    } else if (a < 255) {
      uint32_t alpha = (uint32_t)a;
      uint32_t half = alpha / 2;
      uint32_t r = ((uint32_t)px[0] * 255u + half) / alpha;
      uint32_t g = ((uint32_t)px[1] * 255u + half) / alpha;
      uint32_t b = ((uint32_t)px[2] * 255u + half) / alpha;
      px[0] = (uint8_t)(r > 255u ? 255u : r);
      px[1] = (uint8_t)(g > 255u ? 255u : g);
      px[2] = (uint8_t)(b > 255u ? 255u : b);
    }
  }
}

static bool cropmark_cgimage_to_rgba(CGImageRef image, CropmarkSckResult *out) {
  if (!image) {
    cropmark_set_error(out, 3, "截屏缓冲未初始化。");
    return false;
  }
  size_t width = CGImageGetWidth(image);
  size_t height = CGImageGetHeight(image);
  if (width == 0 || height == 0) {
    cropmark_set_error(out, 3, "截屏尺寸为 0。");
    return false;
  }
  size_t bytes = width * height * 4;
  uint8_t *rgba = (uint8_t *)calloc(bytes, 1);
  if (!rgba) {
    cropmark_set_error(out, 3, "截屏缓冲无效。");
    return false;
  }
  CGColorSpaceRef space = CGColorSpaceCreateDeviceRGB();
  CGContextRef ctx = CGBitmapContextCreate(
      rgba, width, height, 8, width * 4, space,
      kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big);
  CGColorSpaceRelease(space);
  if (!ctx) {
    free(rgba);
    cropmark_set_error(out, 3, "截屏缓冲无效。");
    return false;
  }
  CGContextDrawImage(ctx, CGRectMake(0, 0, width, height), image);
  CGContextRelease(ctx);
  cropmark_unpremultiply_rgba(rgba, width * height);
  out->rgba = rgba;
  out->width = (uint32_t)width;
  out->height = (uint32_t)height;
  out->kind = 0;
  return true;
}

// 获取可共享内容:0 成功;1 超时(回调未在限界内触发);2 失败(权限或其它错误)。
static int32_t cropmark_content(SCShareableContent **outContent, NSError **errorOut) {
  if (outContent) {
    *outContent = nil;
  }
  if (errorOut) {
    *errorOut = nil;
  }
  if (cropmark_shareable_content_denied()) {
    if (errorOut) {
      *errorOut = [NSError errorWithDomain:@"CropmarkScreenCapture"
                                      code:1
                                  userInfo:@{NSLocalizedDescriptionKey : @"not authorized"}];
    }
    return 2;
  }
  dispatch_semaphore_t sema = dispatch_semaphore_create(0);
  CropmarkWaitToken *token = [CropmarkWaitToken new];
  __block SCShareableContent *content = nil;
  __block NSError *contentError = nil;
  [SCShareableContent getShareableContentWithCompletionHandler:^(SCShareableContent *c, NSError *e) {
    int expected = 0;
    if (!atomic_compare_exchange_strong(&token->state, &expected, 1)) {
      return;
    }
    content = c;
    contentError = e;
    dispatch_semaphore_signal(sema);
  }];
  if (dispatch_semaphore_wait(sema, cropmark_wait_deadline()) != 0) {
    int expected = 0;
    if (atomic_compare_exchange_strong(&token->state, &expected, 2)) {
      if (cropmark_timing_enabled()) {
        fprintf(stderr, "Cropmark macos sck: getShareableContent timeout after %ds\n",
                CROPMARK_SCK_WAIT_SECONDS);
      }
      return 1;
    }
    dispatch_semaphore_wait(sema, DISPATCH_TIME_FOREVER);
  }
  if (!content) {
    (void)cropmark_classify_error(contentError);
    if (errorOut) {
      *errorOut = contentError;
    }
    return 2;
  }
  if (outContent) {
    *outContent = content;
  }
  if (errorOut) {
    *errorOut = contentError;
  }
  return 0;
}

static bool cropmark_capture_filter(SCContentFilter *filter, SCStreamConfiguration *config,
                                    CropmarkSckResult *out) {
  dispatch_semaphore_t sema = dispatch_semaphore_create(0);
  CropmarkWaitToken *token = [CropmarkWaitToken new];
  __block CGImageRef captured = NULL;
  __block NSError *capError = nil;
  [SCScreenshotManager captureImageWithFilter:filter
                                configuration:config
                            completionHandler:^(CGImageRef image, NSError *error) {
                              int expected = 0;
                              if (!atomic_compare_exchange_strong(&token->state, &expected, 1)) {
                                return;
                              }
                              if (image) {
                                captured = CGImageRetain(image);
                              }
                              capError = error;
                              dispatch_semaphore_signal(sema);
                            }];
  if (dispatch_semaphore_wait(sema, cropmark_wait_deadline()) != 0) {
    int expected = 0;
    if (atomic_compare_exchange_strong(&token->state, &expected, 2)) {
      if (cropmark_timing_enabled()) {
        fprintf(stderr, "Cropmark macos sck: captureImage timeout after %ds\n",
                CROPMARK_SCK_WAIT_SECONDS);
      }
      cropmark_set_error(out, 6, "ScreenCaptureKit 截取超时。");
      return false;
    }
    dispatch_semaphore_wait(sema, DISPATCH_TIME_FOREVER);
  }
  if (capError || !captured) {
    int kind = cropmark_classify_error(capError);
    cropmark_set_error(out, kind,
                       kind == 1 ? "没有屏幕录制权限，未能截取。" : "ScreenCaptureKit 截取失败。");
    if (captured) {
      CGImageRelease(captured);
    }
    return false;
  }
  bool ok = cropmark_cgimage_to_rgba(captured, out);
  CGImageRelease(captured);
  return ok;
}

static CGFloat cropmark_primary_screen_height(void) {
  CGRect mainBounds = CGDisplayBounds(CGMainDisplayID());
  if (CGRectGetHeight(mainBounds) > 0.0) {
    return CGRectGetHeight(mainBounds);
  }
  NSScreen *primary = [NSScreen screens].firstObject;
  return primary ? NSHeight(primary.frame) : 0.0;
}

static CGDirectDisplayID cropmark_display_id_for_screen(NSScreen *screen) {
  if (!screen) {
    return 0;
  }
  id number = screen.deviceDescription[@"NSScreenNumber"];
  if ([number isKindOfClass:[NSNumber class]]) {
    return (CGDirectDisplayID)[(NSNumber *)number unsignedIntValue];
  }
  return 0;
}

static NSScreen *cropmark_screen_for_display_id(CGDirectDisplayID display_id) {
  if (display_id == 0) {
    return nil;
  }
  for (NSScreen *screen in [NSScreen screens]) {
    if (cropmark_display_id_for_screen(screen) == display_id) {
      return screen;
    }
  }
  return nil;
}

// 精确按 CGDirectDisplayID 查询显示器真实 backingScale，回退到 CG 逻辑矩形与
// CGDisplayCopyDisplayMode，避免两块逻辑尺寸相同的异构 DPI 显示器错配。
static CGFloat cropmark_backing_scale_for_display_id(CGDirectDisplayID display_id,
                                                     CGRect cg_frame) {
  NSScreen *matched = cropmark_screen_for_display_id(display_id);
  if (matched && matched.backingScaleFactor > 0.0) {
    return matched.backingScaleFactor;
  }
  if (display_id != 0) {
    CGDisplayModeRef mode = CGDisplayCopyDisplayMode(display_id);
    if (mode) {
      size_t pw = CGDisplayModeGetPixelWidth(mode);
      size_t lw = CGDisplayModeGetWidth(mode);
      CGDisplayModeRelease(mode);
      if (lw > 0 && pw > 0) {
        return (CGFloat)pw / (CGFloat)lw;
      }
    }
  }
  CGFloat primary_h = cropmark_primary_screen_height();
  for (NSScreen *screen in [NSScreen screens]) {
    NSRect frame = screen.frame;
    CGFloat screen_cg_y = primary_h - NSMaxY(frame);
    if (llround(NSMinX(frame)) == llround(CGRectGetMinX(cg_frame)) &&
        llround(screen_cg_y) == llround(CGRectGetMinY(cg_frame)) &&
        llround(NSWidth(frame)) == llround(CGRectGetWidth(cg_frame)) &&
        llround(NSHeight(frame)) == llround(CGRectGetHeight(cg_frame))) {
      return screen.backingScaleFactor > 0.0 ? screen.backingScaleFactor : 1.0;
    }
  }
  NSScreen *main = [NSScreen mainScreen];
  return main && main.backingScaleFactor > 0.0 ? main.backingScaleFactor : 1.0;
}

static CGFloat cropmark_backing_scale_for_display(SCDisplay *display) {
  if (!display) {
    return 1.0;
  }
  return cropmark_backing_scale_for_display_id(display.displayID, display.frame);
}

static SCDisplay *cropmark_choose_display_for_point(NSArray<SCDisplay *> *displays, CGFloat px,
                                                    CGFloat py) {
  CGPoint point = CGPointMake(px, py);
  for (SCDisplay *display in displays) {
    if (CGRectContainsPoint(display.frame, point)) {
      return display;
    }
  }
  CGDirectDisplayID display_id = 0;
  uint32_t count = 0;
  if (CGGetDisplaysWithPoint(point, 1, &display_id, &count) == kCGErrorSuccess && count > 0) {
    for (SCDisplay *display in displays) {
      if (display.displayID == display_id) {
        return display;
      }
    }
  }
  return displays.firstObject;
}

static SCDisplay *cropmark_choose_display_for_rect(NSArray<SCDisplay *> *displays, CGRect rect,
                                                   int32_t *out_index) {
  SCDisplay *best = nil;
  int32_t best_index = 0;
  double best_area = 0.0;
  int32_t idx = 1;
  for (SCDisplay *display in displays) {
    CGRect inter = CGRectIntersection(display.frame, rect);
    if (!CGRectIsNull(inter) && !CGRectIsEmpty(inter)) {
      double area = (double)CGRectGetWidth(inter) * (double)CGRectGetHeight(inter);
      if (area > best_area) {
        best_area = area;
        best = display;
        best_index = idx;
      }
    }
    idx += 1;
  }
  if (!best) {
    CGPoint center = CGPointMake(CGRectGetMidX(rect), CGRectGetMidY(rect));
    idx = 1;
    for (SCDisplay *display in displays) {
      if (CGRectContainsPoint(display.frame, center)) {
        best = display;
        best_index = idx;
        break;
      }
      idx += 1;
    }
  }
  if (!best && displays.count > 0) {
    best = displays.firstObject;
    best_index = 1;
  }
  if (out_index) {
    *out_index = best_index;
  }
  return best;
}

static void cropmark_fill_monitor_from_cg(CGDirectDisplayID display_id, CGRect cg_bounds,
                                          CropmarkSckMonitor *out) {
  memset(out, 0, sizeof(*out));
  CGFloat primary_h = cropmark_primary_screen_height();
  NSScreen *screen = cropmark_screen_for_display_id(display_id);
  CGFloat scale = cropmark_backing_scale_for_display_id(display_id, cg_bounds);
  if (scale <= 0.0) {
    scale = 1.0;
  }
  NSRect appkit_frame =
      screen ? screen.frame
             : NSMakeRect(CGRectGetMinX(cg_bounds),
                          primary_h - CGRectGetMaxY(cg_bounds),
                          CGRectGetWidth(cg_bounds),
                          CGRectGetHeight(cg_bounds));
  out->display_id = (uint32_t)display_id;
  out->logical_x = (int32_t)llround(NSMinX(appkit_frame));
  out->logical_y = (int32_t)llround(NSMinY(appkit_frame));
  out->logical_w = (uint32_t)llround(CGRectGetWidth(cg_bounds));
  out->logical_h = (uint32_t)llround(CGRectGetHeight(cg_bounds));
  out->cg_x = (int32_t)llround(CGRectGetMinX(cg_bounds));
  out->cg_y = (int32_t)llround(CGRectGetMinY(cg_bounds));
  out->scale = (double)scale;
  out->physical_x = (int32_t)llround(CGRectGetMinX(cg_bounds) * scale);
  out->physical_y = (int32_t)llround(CGRectGetMinY(cg_bounds) * scale);
  out->physical_w = (uint32_t)llround(CGRectGetWidth(cg_bounds) * scale);
  out->physical_h = (uint32_t)llround(CGRectGetHeight(cg_bounds) * scale);
}

static void cropmark_configure_display_capture(SCStreamConfiguration *config, SCDisplay *display,
                                               CGFloat *out_scale) {
  CGFloat scale = cropmark_backing_scale_for_display(display);
  if (scale <= 0.0) {
    scale = 1.0;
  }
  size_t width = (size_t)llround(CGRectGetWidth(display.frame) * scale);
  size_t height = (size_t)llround(CGRectGetHeight(display.frame) * scale);
  config.width = width > 0 ? width : 1;
  config.height = height > 0 ? height : 1;
  if (out_scale) {
    *out_scale = scale;
  }
}

static bool cropmark_capture_chosen_display(SCShareableContent *content, SCDisplay *chosen,
                                            bool shows_cursor, CropmarkSckResult *out) {
  if (!chosen) {
    cropmark_set_error(out, 4, "没有可用的显示器。");
    return false;
  }
  pid_t selfPid = [[NSRunningApplication currentApplication] processIdentifier];
  NSMutableArray<SCRunningApplication *> *excluded = [NSMutableArray array];
  for (SCRunningApplication *application in content.applications) {
    if (application.processID == selfPid) {
      [excluded addObject:application];
      break;
    }
  }
  SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:chosen
                                               excludingApplications:excluded
                                                    exceptingWindows:@[]];
  SCStreamConfiguration *config = [SCStreamConfiguration new];
  CGFloat scale = 1.0;
  cropmark_configure_display_capture(config, chosen, &scale);
  config.showsCursor = shows_cursor ? YES : NO;
  config.capturesAudio = NO;
  out->scale = (double)scale;
  bool ok = cropmark_capture_filter(filter, config, out);
  if (ok) {
    out->scale = (double)scale;
  }
  return ok;
}

// 结合 CGWindowListCopyWindowInfo 校准严格前→后 Z 序与 layer==0/alpha>0.01 过滤，
// 并以 SCShareableContent.windows 验证可抓取性、补齐应用名/标题/归属显示器与 CG 逻辑坐标。
static void cropmark_fill_windows_from_content(SCShareableContent *content, CropmarkSckWindow *out,
                                               int32_t cap, int32_t *count) {
  if (count) {
    *count = 0;
  }
  if (!content || !out || cap <= 0) {
    return;
  }
  pid_t selfPid = [[NSRunningApplication currentApplication] processIdentifier];
  NSMutableDictionary<NSNumber *, SCWindow *> *scById =
      [NSMutableDictionary dictionaryWithCapacity:content.windows.count];
  for (SCWindow *window in content.windows) {
    if (!window.isOnScreen || window.windowLayer != 0) {
      continue;
    }
    if (window.owningApplication.processID == selfPid) {
      continue;
    }
    scById[@(window.windowID)] = window;
  }

  CFArrayRef cgWindows = CGWindowListCopyWindowInfo(
      kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID);
  int32_t n = 0;
  if (cgWindows) {
    CFIndex total = CFArrayGetCount(cgWindows);
    for (CFIndex i = 0; i < total && n < cap; i++) {
      CFTypeRef item = CFArrayGetValueAtIndex(cgWindows, i);
      if (!item || CFGetTypeID(item) != CFDictionaryGetTypeID()) {
        continue;
      }
      CFDictionaryRef info = (CFDictionaryRef)item;
      int32_t layer = cropmark_cf_int_value(CFDictionaryGetValue(info, kCGWindowLayer), -1);
      if (layer != 0) {
        continue;
      }
      if (cropmark_cf_int_value(CFDictionaryGetValue(info, kCGWindowIsOnscreen), 1) == 0) {
        continue;
      }
      if (cropmark_cf_double_value(CFDictionaryGetValue(info, kCGWindowAlpha), 1.0) <= 0.01) {
        continue;
      }
      uint32_t winId = (uint32_t)cropmark_cf_int_value(CFDictionaryGetValue(info, kCGWindowNumber), 0);
      if (winId == 0) {
        continue;
      }
      int32_t pid = cropmark_cf_int_value(CFDictionaryGetValue(info, kCGWindowOwnerPID), 0);
      if (pid == (int32_t)selfPid) {
        continue;
      }
      SCWindow *scWin = scById[@(winId)];
      if (!scWin) {
        continue;
      }
      CGRect bounds = CGRectNull;
      CFTypeRef boundsVal = CFDictionaryGetValue(info, kCGWindowBounds);
      if (boundsVal && CFGetTypeID(boundsVal) == CFDictionaryGetTypeID()) {
        (void)CGRectMakeWithDictionaryRepresentation((CFDictionaryRef)boundsVal, &bounds);
      }
      CGRect frame = scWin.frame;
      if (CGRectGetWidth(frame) < 1.0 || CGRectGetHeight(frame) < 1.0) {
        frame = bounds;
      }
      if (CGRectIsNull(frame) || CGRectGetWidth(frame) < 1.0 || CGRectGetHeight(frame) < 1.0) {
        continue;
      }

      CropmarkSckWindow *slot = &out[n];
      memset(slot, 0, sizeof(*slot));

      NSString *appName = scWin.owningApplication.applicationName ?: @"";
      if (appName.length > 0) {
        cropmark_copy_nsstring(appName, slot->app_name, sizeof(slot->app_name));
      } else {
        cropmark_copy_cfstring(CFDictionaryGetValue(info, kCGWindowOwnerName), slot->app_name,
                               sizeof(slot->app_name));
      }

      NSString *title = scWin.title ?: @"";
      if (title.length > 0) {
        cropmark_copy_nsstring(title, slot->title, sizeof(slot->title));
      } else {
        cropmark_copy_cfstring(CFDictionaryGetValue(info, kCGWindowName), slot->title,
                               sizeof(slot->title));
      }

      if (!cropmark_cstr_has_non_whitespace(slot->title) &&
          !cropmark_cstr_has_non_whitespace(slot->app_name)) {
        continue;
      }

      int32_t displayIdx = 0;
      SCDisplay *display =
          cropmark_choose_display_for_rect(content.displays, frame, &displayIdx);
      CGDirectDisplayID displayId = display ? display.displayID : CGMainDisplayID();
      CGFloat scale = display
                          ? cropmark_backing_scale_for_display_id(display.displayID, display.frame)
                          : cropmark_backing_scale_for_display_id(displayId, frame);
      if (scale <= 0.0) {
        scale = 1.0;
      }
      NSScreen *screen = cropmark_screen_for_display_id(displayId);
      if (screen && screen.localizedName.length > 0) {
        cropmark_copy_nsstring(screen.localizedName, slot->monitor_label,
                               sizeof(slot->monitor_label));
      }

      slot->window_id = winId;
      slot->pid = (uint32_t)scWin.owningApplication.processID;
      slot->display_id = (uint32_t)displayId;
      slot->display_index = displayIdx;
      slot->logical_x = (double)CGRectGetMinX(frame);
      slot->logical_y = (double)CGRectGetMinY(frame);
      slot->logical_w = (double)CGRectGetWidth(frame);
      slot->logical_h = (double)CGRectGetHeight(frame);
      slot->scale = (double)scale;
      slot->x = (int32_t)llround(slot->logical_x * scale);
      slot->y = (int32_t)llround(slot->logical_y * scale);
      slot->width = (uint32_t)llround(slot->logical_w * scale);
      slot->height = (uint32_t)llround(slot->logical_h * scale);
      n += 1;
    }
    CFRelease(cgWindows);
  }
  if (count) {
    *count = n;
  }
}

void cropmark_sck_free(CropmarkSckResult *out) {
  if (!out) {
    return;
  }
  free(out->rgba);
  free(out->error);
  out->rgba = NULL;
  out->error = NULL;
}

// 返回 CoreGraphics 顶原点全局逻辑指针坐标，与 SCDisplay.frame / SCWindow.frame 同基。
int32_t cropmark_sck_pointer(int32_t *x, int32_t *y) {
  CGPoint loc = CGPointZero;
  CGEventRef ev = CGEventCreate(NULL);
  if (ev) {
    loc = CGEventGetLocation(ev);
    CFRelease(ev);
  } else {
    CGFloat primary_h = cropmark_primary_screen_height();
    NSPoint appkit = [NSEvent mouseLocation];
    loc = CGPointMake(appkit.x, primary_h - appkit.y);
  }
  if (x) {
    *x = (int32_t)llround(loc.x);
  }
  if (y) {
    *y = (int32_t)llround(loc.y);
  }
  return 0;
}

int32_t cropmark_sck_monitor_at_pointer(CropmarkSckMonitor *out) {
  if (!out) {
    return -1;
  }
  memset(out, 0, sizeof(*out));
  int32_t px = 0;
  int32_t py = 0;
  cropmark_sck_pointer(&px, &py);
  CGDirectDisplayID display_id = 0;
  uint32_t count = 0;
  if (CGGetDisplaysWithPoint(CGPointMake((CGFloat)px, (CGFloat)py), 1, &display_id, &count) !=
          kCGErrorSuccess ||
      count == 0 || display_id == 0) {
    display_id = CGMainDisplayID();
  }
  CGRect cg_bounds = CGDisplayBounds(display_id);
  if (CGRectGetWidth(cg_bounds) <= 0.0 || CGRectGetHeight(cg_bounds) <= 0.0) {
    return -1;
  }
  cropmark_fill_monitor_from_cg(display_id, cg_bounds, out);
  return 0;
}

int32_t cropmark_sck_capture_at_point(int32_t px, int32_t py, int32_t shows_cursor,
                                      CropmarkSckResult *out) {
  memset(out, 0, sizeof(*out));
  if (cropmark_sck_ensure_permission() != 0) {
    cropmark_set_error(out, 1, "没有屏幕录制权限，未能截取。");
    return -1;
  }
  NSError *contentError = nil;
  SCShareableContent *content = nil;
  int32_t contentStatus = cropmark_content(&content, &contentError);
  if (contentStatus == 1) {
    cropmark_set_error(out, 5, "ScreenCaptureKit 获取可共享内容超时。");
    return -1;
  }
  if (contentStatus != 0) {
    int kind = cropmark_classify_error(contentError);
    cropmark_set_error(out, kind,
                       kind == 1 ? "没有屏幕录制权限，未能截取。"
                                 : "ScreenCaptureKit 无法获取可共享内容。");
    return -1;
  }
  SCDisplay *chosen = cropmark_choose_display_for_point(content.displays, (CGFloat)px, (CGFloat)py);
  if (!cropmark_capture_chosen_display(content, chosen, shows_cursor != 0, out)) {
    return -1;
  }
  return 0;
}

// 单次 SCShareableContent 合并冻结当前指针屏 + 枚举全显示器窗口列表（R6 启动延迟优化）。
int32_t cropmark_sck_capture_pointer_and_list_windows(int32_t shows_cursor,
                                                      CropmarkSckMonitor *monitor_out,
                                                      CropmarkSckResult *frame_out,
                                                      CropmarkSckWindow *windows_out,
                                                      int32_t windows_cap,
                                                      int32_t *windows_count) {
  if (frame_out) {
    memset(frame_out, 0, sizeof(*frame_out));
  }
  if (monitor_out) {
    memset(monitor_out, 0, sizeof(*monitor_out));
  }
  if (windows_count) {
    *windows_count = 0;
  }
  if (!frame_out || !monitor_out) {
    return -1;
  }
  if (cropmark_sck_ensure_permission() != 0) {
    cropmark_set_error(frame_out, 1, "没有屏幕录制权限，未能截取。");
    return -1;
  }
  NSError *contentError = nil;
  SCShareableContent *content = nil;
  int32_t contentStatus = cropmark_content(&content, &contentError);
  if (contentStatus == 1) {
    cropmark_set_error(frame_out, 5, "ScreenCaptureKit 获取可共享内容超时。");
    return -1;
  }
  if (contentStatus != 0) {
    int kind = cropmark_classify_error(contentError);
    cropmark_set_error(frame_out, kind,
                       kind == 1 ? "没有屏幕录制权限，未能截取。"
                                 : "ScreenCaptureKit 无法获取可共享内容。");
    return -1;
  }
  int32_t px = 0;
  int32_t py = 0;
  cropmark_sck_pointer(&px, &py);
  SCDisplay *chosen = cropmark_choose_display_for_point(content.displays, (CGFloat)px, (CGFloat)py);
  if (!chosen) {
    cropmark_set_error(frame_out, 4, "没有可用的显示器。");
    return -1;
  }
  cropmark_fill_monitor_from_cg(chosen.displayID, chosen.frame, monitor_out);
  if (windows_out && windows_cap > 0) {
    cropmark_fill_windows_from_content(content, windows_out, windows_cap, windows_count);
  }
  if (!cropmark_capture_chosen_display(content, chosen, shows_cursor != 0, frame_out)) {
    return -1;
  }
  return 0;
}

int32_t cropmark_sck_list_displays(CropmarkSckDisplay *out, int32_t cap, int32_t *count) {
  if (count) {
    *count = 0;
  }
  if (cropmark_sck_ensure_permission() != 0) {
    return 1;
  }
  NSError *contentError = nil;
  SCShareableContent *content = nil;
  int32_t contentStatus = cropmark_content(&content, &contentError);
  if (contentStatus == 1) {
    return 3;
  }
  if (contentStatus != 0) {
    return cropmark_classify_error(contentError) == 1 ? 1 : 2;
  }
  int32_t n = 0;
  for (SCDisplay *display in content.displays) {
    if (!out || n >= cap) {
      break;
    }
    CGRect frame = display.frame;
    CGFloat scale = cropmark_backing_scale_for_display(display);
    out[n].x = (int32_t)llround(CGRectGetMinX(frame));
    out[n].y = (int32_t)llround(CGRectGetMinY(frame));
    out[n].w = (uint32_t)llround(CGRectGetWidth(frame));
    out[n].h = (uint32_t)llround(CGRectGetHeight(frame));
    out[n].scale = scale > 0 ? (double)scale : 1.0;
    n++;
  }
  if (count) {
    *count = n;
  }
  return 0;
}

int32_t cropmark_sck_capture_display_frame(int32_t x, int32_t y, uint32_t w, uint32_t h,
                                           int32_t shows_cursor, CropmarkSckResult *out) {
  memset(out, 0, sizeof(*out));
  if (cropmark_sck_ensure_permission() != 0) {
    cropmark_set_error(out, 1, "没有屏幕录制权限，未能截取。");
    return -1;
  }
  NSError *contentError = nil;
  SCShareableContent *content = nil;
  int32_t contentStatus = cropmark_content(&content, &contentError);
  if (contentStatus == 1) {
    cropmark_set_error(out, 5, "ScreenCaptureKit 获取可共享内容超时。");
    return -1;
  }
  if (contentStatus != 0) {
    int kind = cropmark_classify_error(contentError);
    cropmark_set_error(out, kind,
                       kind == 1 ? "没有屏幕录制权限，未能截取。"
                                 : "ScreenCaptureKit 无法获取可共享内容。");
    return -1;
  }
  SCDisplay *chosen = nil;
  for (SCDisplay *display in content.displays) {
    CGRect frame = display.frame;
    if (llround(CGRectGetMinX(frame)) == x && llround(CGRectGetMinY(frame)) == y &&
        llround(CGRectGetWidth(frame)) == (long long)w &&
        llround(CGRectGetHeight(frame)) == (long long)h) {
      chosen = display;
      break;
    }
  }
  if (!cropmark_capture_chosen_display(content, chosen, shows_cursor != 0, out)) {
    return -1;
  }
  return 0;
}

int32_t cropmark_sck_capture_window(uint32_t window_id, int32_t include_shadow,
                                    CropmarkSckResult *out) {
  memset(out, 0, sizeof(*out));
  if (cropmark_sck_ensure_permission() != 0) {
    cropmark_set_error(out, 1, "没有屏幕录制权限，未能截取。");
    return -1;
  }
  NSError *contentError = nil;
  SCShareableContent *content = nil;
  int32_t contentStatus = cropmark_content(&content, &contentError);
  if (contentStatus == 1) {
    cropmark_set_error(out, 5, "ScreenCaptureKit 获取可共享内容超时。");
    return -1;
  }
  if (contentStatus != 0) {
    int kind = cropmark_classify_error(contentError);
    cropmark_set_error(out, kind,
                       kind == 1 ? "没有屏幕录制权限，未能截取。"
                                 : "ScreenCaptureKit 无法获取可共享内容。");
    return -1;
  }
  SCWindow *chosen = nil;
  pid_t selfPid = [[NSRunningApplication currentApplication] processIdentifier];
  for (SCWindow *window in content.windows) {
    if (window.windowID == window_id) {
      if (window.owningApplication.processID == selfPid) {
        cropmark_set_error(out, 2, "窗口截取不含本工具界面。");
        return -1;
      }
      chosen = window;
      break;
    }
  }
  if (!chosen) {
    cropmark_set_error(out, 2, "找不到该窗口。");
    return -1;
  }
  if (!chosen.isOnScreen) {
    cropmark_set_error(out, 2, "目标窗口已最小化或不可见。");
    return -1;
  }
  SCContentFilter *filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:chosen];
  CGFloat scale = 0.0;
  CGRect targetRect = chosen.frame;
  if (@available(macOS 14.0, *)) {
    if (filter.pointPixelScale > 0.0f) {
      scale = (CGFloat)filter.pointPixelScale;
    }
    if (include_shadow != 0) {
      CGRect contentRect = filter.contentRect;
      if (CGRectGetWidth(contentRect) >= 1.0 && CGRectGetHeight(contentRect) >= 1.0) {
        targetRect = contentRect;
      }
    }
  }
  if (scale <= 0.0) {
    int32_t unusedIdx = 0;
    SCDisplay *owningDisplay =
        cropmark_choose_display_for_rect(content.displays, chosen.frame, &unusedIdx);
    if (owningDisplay) {
      scale = cropmark_backing_scale_for_display_id(owningDisplay.displayID, owningDisplay.frame);
    } else {
      scale = cropmark_backing_scale_for_display_id(CGMainDisplayID(), chosen.frame);
    }
  }
  if (scale <= 0.0) {
    scale = 1.0;
  }
  size_t width = (size_t)llround(CGRectGetWidth(targetRect) * scale);
  size_t height = (size_t)llround(CGRectGetHeight(targetRect) * scale);
  SCStreamConfiguration *config = [SCStreamConfiguration new];
  config.width = width > 0 ? width : 1;
  config.height = height > 0 ? height : 1;
  config.showsCursor = NO;
  config.capturesAudio = NO;
  config.backgroundColor = CGColorGetConstantColor(kCGColorClear);
  if (@available(macOS 14.0, *)) {
    if ([config respondsToSelector:@selector(setIgnoreShadowsSingleWindow:)]) {
      config.ignoreShadowsSingleWindow = include_shadow != 0 ? NO : YES;
    }
  }
  out->scale = (double)scale;
  if (!cropmark_capture_filter(filter, config, out)) {
    return -1;
  }
  out->scale = (double)scale;
  return 0;
}

int32_t cropmark_sck_list_windows(CropmarkSckWindow *out, int32_t cap, int32_t *count) {
  if (count) {
    *count = 0;
  }
  if (cropmark_sck_ensure_permission() != 0) {
    return 1;
  }
  NSError *contentError = nil;
  SCShareableContent *content = nil;
  int32_t contentStatus = cropmark_content(&content, &contentError);
  if (contentStatus == 1) {
    return 3;
  }
  if (contentStatus != 0) {
    return cropmark_classify_error(contentError) == 1 ? 1 : 2;
  }
  cropmark_fill_windows_from_content(content, out, cap, count);
  return 0;
}

// ---------------------------------------------------------------------------
// R7:元素级吸附。窗口级用 CGWindowListCopyWindowInfo,控件级用 Accessibility
// API(AXUIElement);这里只做系统取值,帧像素 ↔ CG 全局点坐标的换算与命中栈
// 组装在 Rust 侧完成。坐标契约:输入/输出矩形都是 CG 全局点坐标(y 向下,
// 主屏左上为原点);返回矩形由 Rust 按 backingScale 换算为屏幕物理像素。
// 所有调用失败返回非 0 状态,不抛出、不中止进程。
// ---------------------------------------------------------------------------

typedef struct CropmarkSnapDisplay {
  int32_t logical_x;   // NSMinX(点,AppKit 底原点)
  int32_t logical_y;   // NSMinY(点,AppKit 底原点)
  uint32_t logical_w;  // NSWidth(点)
  uint32_t logical_h;  // NSHeight(点)
  int32_t primary_h;   // 主屏高度(点):CG(y 向下)/ AppKit(y 向上)翻转基准
} CropmarkSnapDisplay;

typedef struct CropmarkSnapWindow {
  double x;         // CG 全局点坐标
  double y;
  double width;
  double height;
  int32_t pid;      // 属主进程(控件级查询与该进程窗口归属判定用)
  char title[256];  // 窗口标题;缺失时用属主名
} CropmarkSnapWindow;

typedef struct CropmarkSnapAxItem {
  double x;         // CG 全局点坐标
  double y;
  double width;
  double height;
  char role[64];    // AXRole
  char label[256];  // AXTitle / AXDescription / AXValue 首个可用字符串
} CropmarkSnapAxItem;

static void cropmark_snap_copy_cfstring(CFTypeRef value, char *buffer, size_t cap) {
  if (!buffer || cap == 0) {
    return;
  }
  buffer[0] = 0;
  if (!value || CFGetTypeID(value) != CFStringGetTypeID()) {
    return;
  }
  if (!CFStringGetCString((CFStringRef)value, buffer, (CFIndex)cap, kCFStringEncodingUTF8)) {
    buffer[0] = 0;
  }
}

// CFNumber/CFBoolean 统一取整数值;类型不符或读取失败回退默认值。
static int32_t cropmark_snap_int_value(CFTypeRef value, int32_t fallback) {
  if (!value) {
    return fallback;
  }
  if (CFGetTypeID(value) == CFBooleanGetTypeID()) {
    return CFBooleanGetValue((CFBooleanRef)value) ? 1 : 0;
  }
  if (CFGetTypeID(value) != CFNumberGetTypeID()) {
    return fallback;
  }
  int32_t result = fallback;
  if (!CFNumberGetValue((CFNumberRef)value, kCFNumberIntType, &result)) {
    return fallback;
  }
  return result;
}

static double cropmark_snap_double_value(CFTypeRef value, double fallback) {
  if (!value || CFGetTypeID(value) != CFNumberGetTypeID()) {
    return fallback;
  }
  double result = fallback;
  if (!CFNumberGetValue((CFNumberRef)value, kCFNumberDoubleType, &result)) {
    return fallback;
  }
  return result;
}

// 窗口级命中可用性:CGWindowList 给出的跨应用窗口信息依赖屏幕录制权限
// (截取流程进入选区时已具备);缺失时按不可用回退自由框选。
int32_t cropmark_snap_window_level_available(void) {
  return CGPreflightScreenCaptureAccess() ? 1 : 0;
}

// 辅助功能授权预检(不弹窗)。
int32_t cropmark_snap_ax_trusted(void) {
  return AXIsProcessTrusted() ? 1 : 0;
}

// 未授权时每进程只发出一次系统授权提示(文案由系统本地化);已授权返回 1,
// 已提示过或未授权返回 0,调用方据此降级窗口级。
// 必须在主线程调用:提示可能拉起系统界面。worker 只读 Rust 侧发布的结果。
static atomic_bool g_snap_ax_prompted = false;

int32_t cropmark_snap_ax_prompt_if_needed(void) {
  if (AXIsProcessTrusted()) {
    return 1;
  }
  if (atomic_exchange(&g_snap_ax_prompted, true)) {
    return 0;
  }
  const void *keys[1] = {(const void *)kAXTrustedCheckOptionPrompt};
  const void *values[1] = {(const void *)kCFBooleanTrue};
  CFDictionaryRef options = CFDictionaryCreate(kCFAllocatorDefault, keys, values, 1,
                                               &kCFTypeDictionaryKeyCallBacks,
                                               &kCFTypeDictionaryValueCallBacks);
  if (!options) {
    return 0;
  }
  Boolean trusted = AXIsProcessTrustedWithOptions(options);
  CFRelease(options);
  return trusted ? 1 : 0;
}

// 按逻辑原点匹配显示器(帧像素换算到 CG 全局点的基准);找不到返回 -1。
// 必须在主线程调用:NSScreen 属于 AppKit。worker 使用调用前拷走的几何。
int32_t cropmark_snap_display(int32_t logical_x, int32_t logical_y, CropmarkSnapDisplay *out) {
  if (!out) {
    return -1;
  }
  memset(out, 0, sizeof(*out));
  NSScreen *matched = nil;
  for (NSScreen *screen in [NSScreen screens]) {
    NSRect frame = screen.frame;
    if ((int32_t)llround(NSMinX(frame)) == logical_x &&
        (int32_t)llround(NSMinY(frame)) == logical_y) {
      matched = screen;
      break;
    }
  }
  if (!matched) {
    NSPoint probe = NSMakePoint((CGFloat)logical_x + 1.0, (CGFloat)logical_y + 1.0);
    for (NSScreen *screen in [NSScreen screens]) {
      if (NSPointInRect(probe, screen.frame)) {
        matched = screen;
        break;
      }
    }
  }
  if (!matched) {
    return -1;
  }
  NSRect frame = matched.frame;
  NSArray<NSScreen *> *screens = [NSScreen screens];
  NSScreen *primary = screens.firstObject;
  CGFloat primary_h = primary ? NSHeight(primary.frame) : NSHeight(frame);
  out->logical_x = (int32_t)llround(NSMinX(frame));
  out->logical_y = (int32_t)llround(NSMinY(frame));
  out->logical_w = (uint32_t)llround(NSWidth(frame));
  out->logical_h = (uint32_t)llround(NSHeight(frame));
  out->primary_h = (int32_t)llround(primary_h);
  return 0;
}

// 指针处自顶向下的在屏窗口列表(CGWindowList 前后序);本进程窗口(选区壳、
// 贴图等)与桌面元素跳过。0 成功(count 可为 0),非 0 表示 API 不可用。
// 可在 worker 线程调用:只用 CGWindowList 与 getpid,不触碰 AppKit。
int32_t cropmark_snap_windows_at(double px, double py, CropmarkSnapWindow *out, int32_t cap,
                                 int32_t *count) {
  if (count) {
    *count = 0;
  }
  if (!out || cap <= 0) {
    return -1;
  }
  CFArrayRef windows = CGWindowListCopyWindowInfo(
      kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID);
  if (!windows) {
    return 2;
  }
  int32_t self_pid = (int32_t)getpid();
  CGPoint point = CGPointMake((CGFloat)px, (CGFloat)py);
  int32_t n = 0;
  CFIndex total = CFArrayGetCount(windows);
  for (CFIndex i = 0; i < total && n < cap; i++) {
    CFTypeRef item = CFArrayGetValueAtIndex(windows, i);
    if (!item || CFGetTypeID(item) != CFDictionaryGetTypeID()) {
      continue;
    }
    CFDictionaryRef info = (CFDictionaryRef)item;
    // Dock 的透明全屏窗口仍可能报告 alpha=1、onscreen=true,且
    // kCGWindowListExcludeDesktopElements 不会排除它。保留普通/浮动/模态
    // 应用窗口,跳过桌面及 Dock/菜单/状态栏等系统层,避免全屏命中遮住目标。
    int32_t layer = cropmark_snap_int_value(CFDictionaryGetValue(info, kCGWindowLayer),
                                           kCGNormalWindowLevel);
    if (layer < kCGNormalWindowLevel || layer >= kCGDockWindowLevel) {
      continue;
    }
    CFTypeRef bounds_value = CFDictionaryGetValue(info, kCGWindowBounds);
    CGRect bounds = CGRectNull;
    if (!bounds_value || CFGetTypeID(bounds_value) != CFDictionaryGetTypeID() ||
        !CGRectMakeWithDictionaryRepresentation((CFDictionaryRef)bounds_value, &bounds)) {
      continue;
    }
    if (bounds.size.width < 1.0 || bounds.size.height < 1.0) {
      continue;
    }
    if (!CGRectContainsPoint(bounds, point)) {
      continue;
    }
    int32_t pid = cropmark_snap_int_value(CFDictionaryGetValue(info, kCGWindowOwnerPID), 0);
    if (pid == self_pid) {
      continue;
    }
    if (cropmark_snap_int_value(CFDictionaryGetValue(info, kCGWindowIsOnscreen), 1) == 0) {
      continue;
    }
    if (cropmark_snap_double_value(CFDictionaryGetValue(info, kCGWindowAlpha), 1.0) <= 0.01) {
      continue;
    }
    CropmarkSnapWindow *slot = &out[n];
    memset(slot, 0, sizeof(*slot));
    slot->x = (double)CGRectGetMinX(bounds);
    slot->y = (double)CGRectGetMinY(bounds);
    slot->width = (double)CGRectGetWidth(bounds);
    slot->height = (double)CGRectGetHeight(bounds);
    slot->pid = pid;
    cropmark_snap_copy_cfstring(CFDictionaryGetValue(info, kCGWindowName), slot->title,
                                sizeof(slot->title));
    if (slot->title[0] == 0) {
      cropmark_snap_copy_cfstring(CFDictionaryGetValue(info, kCGWindowOwnerName), slot->title,
                                  sizeof(slot->title));
    }
    n++;
  }
  CFRelease(windows);
  if (count) {
    *count = n;
  }
  return 0;
}

// AX 属性字符串;缺失/类型不符留空。
static void cropmark_snap_ax_attribute_string(AXUIElementRef element, CFStringRef attribute,
                                              char *buffer, size_t cap) {
  if (!buffer || cap == 0) {
    return;
  }
  buffer[0] = 0;
  CFTypeRef value = NULL;
  if (AXUIElementCopyAttributeValue(element, attribute, &value) != kAXErrorSuccess || !value) {
    return;
  }
  cropmark_snap_copy_cfstring(value, buffer, cap);
  CFRelease(value);
}

// AX 元素帧(CG 全局点坐标);position/size 任一缺失返回 false。
static bool cropmark_snap_ax_frame(AXUIElementRef element, CGRect *out) {
  CFTypeRef position_value = NULL;
  CFTypeRef size_value = NULL;
  CGPoint position = CGPointZero;
  CGSize size = CGSizeZero;
  bool ok = false;
  if (AXUIElementCopyAttributeValue(element, kAXPositionAttribute, &position_value) ==
          kAXErrorSuccess &&
      position_value &&
      AXValueGetValue((AXValueRef)position_value, kAXValueCGPointType, &position)) {
    if (AXUIElementCopyAttributeValue(element, kAXSizeAttribute, &size_value) == kAXErrorSuccess &&
        size_value && AXValueGetValue((AXValueRef)size_value, kAXValueCGSizeType, &size)) {
      out->origin = position;
      out->size = size;
      ok = true;
    }
  }
  if (position_value) {
    CFRelease(position_value);
  }
  if (size_value) {
    CFRelease(size_value);
  }
  return ok;
}

// 控件可读名称:标题优先,其次描述,再次值(仅字符串)。
static void cropmark_snap_ax_label(AXUIElementRef element, char *buffer, size_t cap) {
  if (!buffer || cap == 0) {
    return;
  }
  buffer[0] = 0;
  CFStringRef attributes[3] = {kAXTitleAttribute, kAXDescriptionAttribute, kAXValueAttribute};
  for (size_t i = 0; i < 3; i++) {
    cropmark_snap_ax_attribute_string(element, attributes[i], buffer, cap);
    if (buffer[0] != 0) {
      return;
    }
  }
}

// 指定进程在指针处自最深控件到窗口的 AX 链(CG 全局点坐标)。AXWindow 不入栈
// (顶层窗口由窗口级条目承担),零尺寸元素跳过,深度/数量有界。0 成功(可空链),
// 1 无命中/进程无辅助功能元素,2 未授权或创建失败。
// 可在 worker 线程调用:不触碰 AppKit。目标无响应时超时返回,不拖住选区壳。
int32_t cropmark_snap_ax_chain(int32_t pid, double px, double py, CropmarkSnapAxItem *out,
                               int32_t cap, int32_t *count) {
  if (count) {
    *count = 0;
  }
  if (!out || cap <= 0 || pid <= 0) {
    return -1;
  }
  if (!AXIsProcessTrusted()) {
    return 2;
  }
  AXUIElementRef app = AXUIElementCreateApplication((pid_t)pid);
  if (!app) {
    return 2;
  }
  // 目标应用无响应时不拖住选区壳(壳在主线程泵事件):AX 默认消息超时可达
  // 数秒,这里压到 250ms,超时返回失败按无命中降级窗口级。
  (void)AXUIElementSetMessagingTimeout(app, 0.25f);
  AXUIElementRef current = NULL;
  AXError status = AXUIElementCopyElementAtPosition(app, (float)px, (float)py, &current);
  CFRelease(app);
  if (status != kAXErrorSuccess || !current) {
    return 1;
  }
  pid_t element_pid = 0;
  if (AXUIElementGetPid(current, &element_pid) == kAXErrorSuccess && element_pid != (pid_t)pid) {
    CFRelease(current);
    return 1;
  }
  int32_t n = 0;
  for (int depth = 0; current && depth < 32 && n < cap; depth++) {
    char role[64];
    cropmark_snap_ax_attribute_string(current, kAXRoleAttribute, role, sizeof(role));
    bool is_window = role[0] != 0 && strcmp(role, "AXWindow") == 0;
    if (!is_window) {
      CGRect frame = CGRectNull;
      if (cropmark_snap_ax_frame(current, &frame) && frame.size.width >= 1.0 &&
          frame.size.height >= 1.0) {
        CropmarkSnapAxItem *slot = &out[n];
        memset(slot, 0, sizeof(*slot));
        slot->x = (double)frame.origin.x;
        slot->y = (double)frame.origin.y;
        slot->width = (double)frame.size.width;
        slot->height = (double)frame.size.height;
        memcpy(slot->role, role, sizeof(slot->role));
        cropmark_snap_ax_label(current, slot->label, sizeof(slot->label));
        n++;
      }
    }
    if (is_window) {
      CFRelease(current);
      current = NULL;
      break;
    }
    CFTypeRef parent = NULL;
    if (AXUIElementCopyAttributeValue(current, kAXParentAttribute, &parent) != kAXErrorSuccess) {
      parent = NULL;
    }
    CFRelease(current);
    current = (AXUIElementRef)parent;
  }
  if (current) {
    CFRelease(current);
  }
  if (count) {
    *count = n;
  }
  return 0;
}
