// Native macOS Cocoa + WKWebView + NSStatusBar + FSEvents bridge for Usage Watch.
// Compiled by build.rs via clang against Cocoa, WebKit, and CoreServices frameworks.

#import <Cocoa/Cocoa.h>
#ifdef UW_SPARKLE_LAB
#import "sparkle.m"
#endif
#import <WebKit/WebKit.h>
#import <CoreServices/CoreServices.h>
#include <stdint.h>
#include <stdbool.h>
#include <string.h>

// Rust callbacks exported via #[no_mangle]
extern bool uw_rust_get_asset(
    const char *path,
    const char **out_mime,
    const uint8_t **out_data,
    size_t *out_len
);
extern void uw_rust_run_ui_task(void *task_ptr);

typedef struct {
    int32_t x;
    int32_t y;
    int32_t width;
    int32_t height;
} UWDipRect;

typedef struct {
    bool window_visible;
    bool pinned;
    const char *updater_status;
    const char *latest_version; // nullable
    bool can_auto_update;
} UWTrayMenuQuery;

typedef void (*UWWebMessageCb)(void *ctx, const char *json_str);
typedef void (*UWReadyCb)(void *ctx);
typedef void (*UWProcessFailedCb)(void *ctx, int32_t kind);
typedef void (*UWTrayCmdCb)(void *ctx, int32_t cmd_id);
typedef void (*UWBoundsChangedCb)(void *ctx, UWDipRect rect);
typedef void (*UWVisibilityChangedCb)(void *ctx, bool visible);
typedef void (*UWQueryTrayCb)(void *ctx, UWTrayMenuQuery *out_state);
typedef void (*UWBeforeQuitCb)(void *ctx);

typedef struct {
    void *ctx;
    UWWebMessageCb on_web_message;
    UWReadyCb on_ready;
    UWProcessFailedCb on_process_failed;
    UWTrayCmdCb on_tray_command;
    UWBoundsChangedCb on_bounds_changed;
    UWVisibilityChangedCb on_visibility_changed;
    UWQueryTrayCb on_query_tray_state;
    UWBeforeQuitCb on_before_quit;
} UWMacCallbacks;

// Tray command IDs matching Rust enum
enum {
    UW_CMD_TOGGLE_WINDOW = 1,
    UW_CMD_TOGGLE_PIN = 2,
    UW_CMD_SNAP_TR = 3,
    UW_CMD_SNAP_BR = 4,
    UW_CMD_SNAP_TL = 5,
    UW_CMD_SNAP_BL = 6,
    UW_CMD_REFRESH = 7,
    UW_CMD_DISCOVER_ACP = 8,
    UW_CMD_UPDATE_ACTION = 9,
    UW_CMD_CHECK_UPDATES = 10,
    UW_CMD_QUIT = 11,
};

static const int32_t UW_MIN_WIDTH = 240;
static const int32_t UW_MIN_HEIGHT = 96;
static const int32_t UW_MARGIN = 14;

static CGFloat primary_screen_height(void) {
    [NSApplication sharedApplication];
    NSArray<NSScreen *> *screens = [NSScreen screens];
    if (screens.count > 0) {
        return screens[0].frame.size.height;
    }
    NSScreen *main = [NSScreen mainScreen];
    return main ? main.frame.size.height : 900.0;
}

static UWDipRect nsrect_to_dip(NSRect r) {
    CGFloat ph = primary_screen_height();
    UWDipRect out;
    out.x = (int32_t)llround(r.origin.x);
    out.y = (int32_t)llround(ph - (r.origin.y + r.size.height));
    out.width = (int32_t)llround(r.size.width);
    out.height = (int32_t)llround(r.size.height);
    return out;
}

static NSRect dip_to_nsrect(UWDipRect d) {
    CGFloat ph = primary_screen_height();
    CGFloat y = ph - (CGFloat)(d.y + d.height);
    return NSMakeRect((CGFloat)d.x, y, (CGFloat)d.width, (CGFloat)d.height);
}

static NSScreen *screen_for_dip_rect(UWDipRect r) {
    NSArray<NSScreen *> *screens = [NSScreen screens];
    if (screens.count == 0) {
        return [NSScreen mainScreen];
    }
    CGFloat cx = (CGFloat)r.x + (CGFloat)r.width * 0.5;
    CGFloat cy = (CGFloat)r.y + (CGFloat)r.height * 0.5;
    NSScreen *best = screens[0];
    CGFloat bestDist = CGFLOAT_MAX;
    for (NSScreen *s in screens) {
        UWDipRect sf = nsrect_to_dip(s.frame);
        if (cx >= sf.x && cx <= sf.x + sf.width && cy >= sf.y && cy <= sf.y + sf.height) {
            return s;
        }
        CGFloat sx = (CGFloat)sf.x + (CGFloat)sf.width * 0.5;
        CGFloat sy = (CGFloat)sf.y + (CGFloat)sf.height * 0.5;
        CGFloat dist = hypot(cx - sx, cy - sy);
        if (dist < bestDist) {
            bestDist = dist;
            best = s;
        }
    }
    return best;
}

UWDipRect uw_macos_clamp_bounds(UWDipRect b) {
    NSScreen *scr = screen_for_dip_rect(b);
    UWDipRect wa = scr ? nsrect_to_dip(scr.visibleFrame) : (UWDipRect){0, 25, 1440, 875};
    int32_t max_w = wa.width - UW_MARGIN * 2;
    if (max_w < UW_MIN_WIDTH) max_w = UW_MIN_WIDTH;
    int32_t max_h = wa.height - UW_MARGIN * 2;
    if (max_h < UW_MIN_HEIGHT) max_h = UW_MIN_HEIGHT;

    int32_t w = b.width;
    if (w < UW_MIN_WIDTH) w = UW_MIN_WIDTH;
    if (w > max_w) w = max_w;

    int32_t h = b.height;
    if (h < UW_MIN_HEIGHT) h = UW_MIN_HEIGHT;
    if (h > max_h) h = max_h;

    int32_t min_x = wa.x;
    int32_t max_x = wa.x + wa.width - w;
    if (max_x < min_x) max_x = min_x;
    int32_t x = b.x;
    if (x < min_x) x = min_x;
    if (x > max_x) x = max_x;

    int32_t min_y = wa.y;
    int32_t max_y = wa.y + wa.height - h;
    if (max_y < min_y) max_y = min_y;
    int32_t y = b.y;
    if (y < min_y) y = min_y;
    if (y > max_y) y = max_y;

    return (UWDipRect){x, y, w, h};
}

bool uw_macos_is_bounds_visible(UWDipRect b) {
    NSArray<NSScreen *> *screens = [NSScreen screens];
    for (NSScreen *s in screens) {
        UWDipRect wa = nsrect_to_dip(s.visibleFrame);
        int32_t ix1 = b.x > wa.x ? b.x : wa.x;
        int32_t iy1 = b.y > wa.y ? b.y : wa.y;
        int32_t ix2 = (b.x + b.width) < (wa.x + wa.width) ? (b.x + b.width) : (wa.x + wa.width);
        int32_t iy2 = (b.y + b.height) < (wa.y + wa.height) ? (b.y + b.height) : (wa.y + wa.height);
        if ((ix2 - ix1) >= 60 && (iy2 - iy1) >= 40) {
            return true;
        }
    }
    return false;
}

UWDipRect uw_macos_default_corner_bounds(int32_t width, int32_t height, const char *corner) {
    NSScreen *scr = [NSScreen mainScreen];
    if (!scr && [NSScreen screens].count > 0) scr = [NSScreen screens][0];
    UWDipRect wa = scr ? nsrect_to_dip(scr.visibleFrame) : (UWDipRect){0, 25, 1440, 875};
    int32_t w = width < UW_MIN_WIDTH ? UW_MIN_WIDTH : width;
    int32_t h = height < UW_MIN_HEIGHT ? UW_MIN_HEIGHT : height;
    int32_t max_w = wa.width - UW_MARGIN * 2;
    int32_t max_h = wa.height - UW_MARGIN * 2;
    if (max_w > UW_MIN_WIDTH && w > max_w) w = max_w;
    if (max_h > UW_MIN_HEIGHT && h > max_h) h = max_h;

    int32_t x = wa.x + wa.width - w - UW_MARGIN;
    int32_t y = wa.y + UW_MARGIN;
    if (corner) {
        if (strcmp(corner, "top-left") == 0) {
            x = wa.x + UW_MARGIN;
            y = wa.y + UW_MARGIN;
        } else if (strcmp(corner, "bottom-left") == 0) {
            x = wa.x + UW_MARGIN;
            y = wa.y + wa.height - h - UW_MARGIN;
        } else if (strcmp(corner, "bottom-right") == 0) {
            x = wa.x + wa.width - w - UW_MARGIN;
            y = wa.y + wa.height - h - UW_MARGIN;
        }
    }
    return uw_macos_clamp_bounds((UWDipRect){x, y, w, h});
}

static NSImage *image_from_rgba(const uint8_t *rgba, int32_t px_size, CGFloat pt_size) {
    if (!rgba || px_size <= 0) return nil;
    NSBitmapImageRep *rep = [[NSBitmapImageRep alloc]
        initWithBitmapDataPlanes:NULL
                      pixelsWide:px_size
                      pixelsHigh:px_size
                   bitsPerSample:8
                 samplesPerPixel:4
                        hasAlpha:YES
                        isPlanar:NO
                  colorSpaceName:NSCalibratedRGBColorSpace
                    bitmapFormat:NSBitmapFormatAlphaNonpremultiplied
                     bytesPerRow:px_size * 4
                    bitsPerPixel:32];
    if (!rep) return nil;
    memcpy([rep bitmapData], rgba, (size_t)px_size * (size_t)px_size * 4);
    NSImage *img = [[NSImage alloc] initWithSize:NSMakeSize(pt_size, pt_size)];
    [img addRepresentation:rep];
    return img;
}

// ---------------------------------------------------------------------------
// Custom Borderless Keyable Window
// ---------------------------------------------------------------------------

@interface UWBorderlessWindow : NSWindow
@end

@implementation UWBorderlessWindow
- (BOOL)canBecomeKeyWindow { return YES; }
- (BOOL)canBecomeMainWindow { return YES; }
@end

// ---------------------------------------------------------------------------
// WKURLSchemeHandler serving embedded assets from Rust
// ---------------------------------------------------------------------------

@interface UWAssetSchemeHandler : NSObject <WKURLSchemeHandler>
@end

@implementation UWAssetSchemeHandler
- (void)webView:(WKWebView *)webView startURLSchemeTask:(id<WKURLSchemeTask>)urlSchemeTask {
    (void)webView;
    NSURL *url = urlSchemeTask.request.URL;
    NSString *path = url.path;
    if (!path || path.length == 0 || [path isEqualToString:@"/"]) {
        path = @"/index.html";
    }
    const char *mime = NULL;
    const uint8_t *data = NULL;
    size_t len = 0;
    if (uw_rust_get_asset([path UTF8String], &mime, &data, &len) && data != NULL) {
        NSString *mimeStr = mime ? [NSString stringWithUTF8String:mime] : @"application/octet-stream";
        NSDictionary *headers = @{
            @"Content-Type": mimeStr,
            @"Content-Length": [NSString stringWithFormat:@"%zu", len],
            @"Cache-Control": @"no-store",
            @"Access-Control-Allow-Origin": @"*",
        };
        NSHTTPURLResponse *resp = [[NSHTTPURLResponse alloc]
            initWithURL:url
             statusCode:200
            HTTPVersion:@"HTTP/1.1"
           headerFields:headers];
        [urlSchemeTask didReceiveResponse:resp];
        [urlSchemeTask didReceiveData:[NSData dataWithBytes:data length:len]];
        [urlSchemeTask didFinish];
    } else {
        NSHTTPURLResponse *resp = [[NSHTTPURLResponse alloc]
            initWithURL:url
             statusCode:404
            HTTPVersion:@"HTTP/1.1"
           headerFields:@{@"Content-Type": @"text/plain"}];
        [urlSchemeTask didReceiveResponse:resp];
        [urlSchemeTask didFinish];
    }
}

- (void)webView:(WKWebView *)webView stopURLSchemeTask:(id<WKURLSchemeTask>)urlSchemeTask {
    (void)webView;
    (void)urlSchemeTask;
}
@end

// ---------------------------------------------------------------------------
// Main macOS Controller
// ---------------------------------------------------------------------------

@interface UWMacController : NSObject <
    NSApplicationDelegate,
    NSWindowDelegate,
    WKNavigationDelegate,
    WKUIDelegate,
    WKScriptMessageHandler
>
@property (nonatomic, strong) UWBorderlessWindow *window;
@property (nonatomic, strong) WKWebView *webView;
@property (nonatomic, strong) NSStatusItem *statusItem;
@property (nonatomic, assign) UWMacCallbacks callbacks;
@property (nonatomic, assign) BOOL isLight;
@property (nonatomic, assign) BOOL isQuitting;
@property (nonatomic, assign) BOOL lastVisible;
@property (nonatomic, assign) int verticalAnchor; // 0=none, 1=top, 2=bottom
@property (nonatomic, assign) NSTimeInterval progResizeUntil;
@property (nonatomic, strong) NSTimer *resizeTimer;
@property (nonatomic, strong) NSTimer *saveBoundsTimer;
@property (nonatomic, assign) NSTimeInterval animStart;
@property (nonatomic, assign) double animDuration;
@property (nonatomic, assign) int32_t animStartY;
@property (nonatomic, assign) int32_t animStartH;
@property (nonatomic, assign) UWDipRect animTarget;
@end

@implementation UWMacController

- (void)setupEditMenu {
    NSMenu *mainMenu = [[NSMenu alloc] initWithTitle:@""];
    NSMenuItem *appItem = [[NSMenuItem alloc] init];
    [mainMenu addItem:appItem];
    NSMenu *appMenu = [[NSMenu alloc] initWithTitle:@"Usage Watch"];
    [appMenu addItemWithTitle:@"Quit Usage Watch" action:@selector(handleQuitShortcut:) keyEquivalent:@"q"];
    [appItem setSubmenu:appMenu];

    NSMenuItem *editItem = [[NSMenuItem alloc] init];
    [mainMenu addItem:editItem];
    NSMenu *editMenu = [[NSMenu alloc] initWithTitle:@"Edit"];
    [editMenu addItemWithTitle:@"Undo" action:@selector(undo:) keyEquivalent:@"z"];
    [editMenu addItemWithTitle:@"Redo" action:@selector(redo:) keyEquivalent:@"Z"];
    [editMenu addItem:[NSMenuItem separatorItem]];
    [editMenu addItemWithTitle:@"Cut" action:@selector(cut:) keyEquivalent:@"x"];
    [editMenu addItemWithTitle:@"Copy" action:@selector(copy:) keyEquivalent:@"c"];
    [editMenu addItemWithTitle:@"Paste" action:@selector(paste:) keyEquivalent:@"v"];
    [editMenu addItemWithTitle:@"Select All" action:@selector(selectAll:) keyEquivalent:@"a"];
    [editItem setSubmenu:editMenu];
    [NSApp setMainMenu:mainMenu];
}

- (void)handleQuitShortcut:(id)sender {
    (void)sender;
    if (self.callbacks.on_tray_command) {
        self.callbacks.on_tray_command(self.callbacks.ctx, UW_CMD_QUIT);
    }
}

- (void)notifyVisibility:(BOOL)visible {
    if (self.lastVisible != visible) {
        self.lastVisible = visible;
        if (self.callbacks.on_visibility_changed) {
            self.callbacks.on_visibility_changed(self.callbacks.ctx, visible ? true : false);
        }
    }
}

- (void)cancelResizeAnim {
    if (self.resizeTimer) {
        [self.resizeTimer invalidate];
        self.resizeTimer = nil;
    }
}

- (UWDipRect)currentBoundsDip {
    return nsrect_to_dip(self.window.frame);
}

- (void)applyBoundsDip:(UWDipRect)b {
    NSRect frame = dip_to_nsrect(b);
    [self.window setFrame:frame display:YES animate:NO];
}

- (void)setThemeLight:(BOOL)light {
    self.isLight = light;
    NSColor *bg = light
        ? [NSColor colorWithSRGBRed:0xEF/255.0 green:0xF2/255.0 blue:0xF6/255.0 alpha:1.0]
        : [NSColor colorWithSRGBRed:0x0E/255.0 green:0x10/255.0 blue:0x14/255.0 alpha:1.0];
    if (@available(macOS 10.14, *)) {
        self.window.appearance = [NSAppearance appearanceNamed:
            light ? NSAppearanceNameAqua : NSAppearanceNameDarkAqua];
    }
    self.window.contentView.layer.backgroundColor = bg.CGColor;
}

- (void)setPinned:(BOOL)pinned {
    if (pinned) {
        [self.window setLevel:NSFloatingWindowLevel];
        [self.window setCollectionBehavior:
            NSWindowCollectionBehaviorCanJoinAllSpaces |
            NSWindowCollectionBehaviorFullScreenAuxiliary];
    } else {
        [self.window setLevel:NSNormalWindowLevel];
        [self.window setCollectionBehavior:NSWindowCollectionBehaviorMoveToActiveSpace];
    }
}

- (void)showAndFocus {
    [NSApp activateIgnoringOtherApps:YES];
    [self.window makeKeyAndOrderFront:nil];
    [self notifyVisibility:YES];
}

- (void)hideWindow {
    [self.window orderOut:nil];
    [self notifyVisibility:NO];
}

- (void)snapToCorner:(const char *)corner {
    [self cancelResizeAnim];
    UWDipRect cur = [self currentBoundsDip];
    NSScreen *scr = screen_for_dip_rect(cur);
    UWDipRect wa = scr ? nsrect_to_dip(scr.visibleFrame) : (UWDipRect){0, 25, 1440, 875};
    int32_t max_w = wa.width - UW_MARGIN * 2;
    if (max_w < UW_MIN_WIDTH) max_w = UW_MIN_WIDTH;
    int32_t max_h = wa.height - UW_MARGIN * 2;
    if (max_h < UW_MIN_HEIGHT) max_h = UW_MIN_HEIGHT;
    int32_t w = cur.width < max_w ? cur.width : max_w;
    int32_t h = cur.height < max_h ? cur.height : max_h;

    int32_t x = wa.x + wa.width - w - UW_MARGIN;
    int32_t y = wa.y + UW_MARGIN;
    int anchor = 1;
    if (corner) {
        if (strcmp(corner, "top-left") == 0) {
            x = wa.x + UW_MARGIN;
            y = wa.y + UW_MARGIN;
            anchor = 1;
        } else if (strcmp(corner, "bottom-left") == 0) {
            x = wa.x + UW_MARGIN;
            y = wa.y + wa.height - h - UW_MARGIN;
            anchor = 2;
        } else if (strcmp(corner, "bottom-right") == 0) {
            x = wa.x + wa.width - w - UW_MARGIN;
            y = wa.y + wa.height - h - UW_MARGIN;
            anchor = 2;
        }
    }
    self.verticalAnchor = anchor;
    UWDipRect next = uw_macos_clamp_bounds((UWDipRect){x, y, w, h});
    self.progResizeUntil = [[NSDate date] timeIntervalSinceReferenceDate] + 0.25;
    [self applyBoundsDip:next];
    if (self.callbacks.on_bounds_changed) {
        self.callbacks.on_bounds_changed(self.callbacks.ctx, next);
    }
}

- (void)fitToHeight:(int32_t)desired autoFlag:(BOOL)isAuto instant:(BOOL)instant autoFitEnabled:(BOOL)autoFitEnabled {
    if (isAuto && !autoFitEnabled) return;
    UWDipRect cur = [self currentBoundsDip];
    NSScreen *scr = screen_for_dip_rect(cur);
    UWDipRect wa = scr ? nsrect_to_dip(scr.visibleFrame) : (UWDipRect){0, 25, 1440, 875};
    int32_t max_h = wa.height - UW_MARGIN * 2;
    if (max_h < UW_MIN_HEIGHT) max_h = UW_MIN_HEIGHT;
    int32_t next_h = desired;
    if (next_h < UW_MIN_HEIGHT) next_h = UW_MIN_HEIGHT;
    if (next_h > max_h) next_h = max_h;

    if (self.resizeTimer && self.animTarget.height == next_h && self.animTarget.width == cur.width && !instant) {
        return;
    }
    [self cancelResizeAnim];
    if (abs(next_h - cur.height) < 2) return;

    if (self.verticalAnchor == 0) {
        int32_t distTop = cur.y - wa.y;
        int32_t distBot = (wa.y + wa.height) - (cur.y + cur.height);
        self.verticalAnchor = (distBot < distTop) ? 2 : 1;
    }
    int32_t next_y = (self.verticalAnchor == 2) ? (cur.y + cur.height - next_h) : cur.y;
    UWDipRect target = uw_macos_clamp_bounds((UWDipRect){cur.x, next_y, cur.width, next_h});

    double dur = abs(next_h - cur.height) > 160 ? 0.18 : 0.135;
    int32_t dy = target.y - cur.y;
    int32_t dh = target.height - cur.height;
    self.progResizeUntil = [[NSDate date] timeIntervalSinceReferenceDate] + dur + 0.22;

    if (instant || !self.window.isVisible || (abs(dh) <= 10 && abs(dy) <= 10)) {
        [self applyBoundsDip:target];
        if (self.callbacks.on_bounds_changed) {
            self.callbacks.on_bounds_changed(self.callbacks.ctx, target);
        }
        return;
    }

    self.animStart = [[NSDate date] timeIntervalSinceReferenceDate];
    self.animDuration = dur;
    self.animStartY = cur.y;
    self.animStartH = cur.height;
    self.animTarget = target;
    self.resizeTimer = [NSTimer scheduledTimerWithTimeInterval:0.016
                                                        target:self
                                                      selector:@selector(stepResizeAnim:)
                                                      userInfo:nil
                                                       repeats:YES];
}

- (void)stepResizeAnim:(NSTimer *)timer {
    (void)timer;
    double elapsed = [[NSDate date] timeIntervalSinceReferenceDate] - self.animStart;
    double t = elapsed / self.animDuration;
    if (t > 1.0) t = 1.0;
    double ease = 1.0 - pow(1.0 - t, 3.0);
    int32_t y = self.animStartY + (int32_t)llround((double)(self.animTarget.y - self.animStartY) * ease);
    int32_t h = self.animStartH + (int32_t)llround((double)(self.animTarget.height - self.animStartH) * ease);
    self.progResizeUntil = [[NSDate date] timeIntervalSinceReferenceDate] + 0.18;
    [self applyBoundsDip:(UWDipRect){self.animTarget.x, y, self.animTarget.width, h}];

    if (t >= 1.0) {
        [self cancelResizeAnim];
        self.progResizeUntil = [[NSDate date] timeIntervalSinceReferenceDate] + 0.18;
        if (self.callbacks.on_bounds_changed) {
            self.callbacks.on_bounds_changed(self.callbacks.ctx, self.animTarget);
        }
    }
}

- (void)startDrag {
    [self cancelResizeAnim];
    NSEvent *ev = [NSApp currentEvent];
    if (ev && [self.window respondsToSelector:@selector(performWindowDragWithEvent:)]) {
        [self.window performWindowDragWithEvent:ev];
    }
}

- (void)startResizeEdge:(const char *)edge {
    if (!edge) return;
    [self cancelResizeAnim];

    bool left = strchr(edge, 'w') != NULL;
    bool right = strchr(edge, 'e') != NULL;
    bool top = strchr(edge, 'n') != NULL;
    bool bottom = strchr(edge, 's') != NULL;
    if (!left && !right && !top && !bottom) return;

    NSPoint startMouse = [NSEvent mouseLocation];
    NSRect startFrame = self.window.frame;
    BOOL tracking = YES;
    while (tracking) {
        NSEvent *ev = [self.window nextEventMatchingMask:(NSEventMaskLeftMouseDragged | NSEventMaskLeftMouseUp)
                                               untilDate:[NSDate distantFuture]
                                                  inMode:NSEventTrackingRunLoopMode
                                                 dequeue:YES];
        if (!ev || ev.type == NSEventTypeLeftMouseUp) {
            tracking = NO;
            break;
        }
        NSPoint curMouse = [NSEvent mouseLocation];
        CGFloat dx = curMouse.x - startMouse.x;
        CGFloat dy = curMouse.y - startMouse.y; // Cocoa: up is positive

        NSRect f = startFrame;
        if (right) {
            CGFloat nw = startFrame.size.width + dx;
            if (nw < UW_MIN_WIDTH) nw = UW_MIN_WIDTH;
            f.size.width = nw;
        }
        if (left) {
            CGFloat nw = startFrame.size.width - dx;
            if (nw < UW_MIN_WIDTH) {
                dx = startFrame.size.width - UW_MIN_WIDTH;
                nw = UW_MIN_WIDTH;
            }
            f.origin.x = startFrame.origin.x + dx;
            f.size.width = nw;
        }
        if (top) {
            CGFloat nh = startFrame.size.height + dy;
            if (nh < UW_MIN_HEIGHT) nh = UW_MIN_HEIGHT;
            f.size.height = nh;
        }
        if (bottom) {
            CGFloat nh = startFrame.size.height - dy;
            if (nh < UW_MIN_HEIGHT) {
                dy = startFrame.size.height - UW_MIN_HEIGHT;
                nh = UW_MIN_HEIGHT;
            }
            f.origin.y = startFrame.origin.y + dy;
            f.size.height = nh;
        }
        [self.window setFrame:f display:YES animate:NO];
    }
    [self scheduleSaveBounds];
}

- (void)scheduleSaveBounds {
    if ([[NSDate date] timeIntervalSinceReferenceDate] < self.progResizeUntil) return;
    if (self.saveBoundsTimer) {
        [self.saveBoundsTimer invalidate];
    }
    self.saveBoundsTimer = [NSTimer scheduledTimerWithTimeInterval:0.35
                                                            target:self
                                                          selector:@selector(flushSaveBounds:)
                                                          userInfo:nil
                                                           repeats:NO];
}

- (void)flushSaveBounds:(NSTimer *)timer {
    (void)timer;
    self.saveBoundsTimer = nil;
    if ([[NSDate date] timeIntervalSinceReferenceDate] < self.progResizeUntil) return;
    UWDipRect cur = [self currentBoundsDip];
    NSScreen *scr = screen_for_dip_rect(cur);
    UWDipRect wa = scr ? nsrect_to_dip(scr.visibleFrame) : (UWDipRect){0, 25, 1440, 875};
    int32_t distTop = cur.y - wa.y;
    int32_t distBot = (wa.y + wa.height) - (cur.y + cur.height);
    self.verticalAnchor = (distBot < distTop) ? 2 : 1;
    if (self.callbacks.on_bounds_changed) {
        self.callbacks.on_bounds_changed(self.callbacks.ctx, cur);
    }
}

// NSWindowDelegate
- (void)windowDidMove:(NSNotification *)notification {
    (void)notification;
    [self scheduleSaveBounds];
}

- (void)windowDidResize:(NSNotification *)notification {
    (void)notification;
    [self scheduleSaveBounds];
}

- (BOOL)windowShouldClose:(NSWindow *)sender {
    (void)sender;
    if (!self.isQuitting) {
        [self hideWindow];
        return NO;
    }
    return YES;
}

// Menu Bar (NSStatusBar)
- (void)statusItemClicked:(id)sender {
    (void)sender;
    NSEvent *ev = [NSApp currentEvent];
    BOOL isRight = (ev.type == NSEventTypeRightMouseUp) ||
                   (ev.type == NSEventTypeRightMouseDown) ||
                   ((ev.modifierFlags & NSEventModifierFlagControl) != 0);
    if (!isRight) {
        if (self.callbacks.on_tray_command) {
            self.callbacks.on_tray_command(self.callbacks.ctx, UW_CMD_TOGGLE_WINDOW);
        }
        return;
    }

    UWTrayMenuQuery st = { self.window.isVisible, true, "idle", NULL, false };
    if (self.callbacks.on_query_tray_state) {
        self.callbacks.on_query_tray_state(self.callbacks.ctx, &st);
    }

    NSMenu *menu = [[NSMenu alloc] initWithTitle:@"Usage Watch"];
    NSMenuItem *toggle = [[NSMenuItem alloc]
        initWithTitle:(st.window_visible ? @"Hide Window" : @"Show Window")
               action:@selector(menuAction:)
        keyEquivalent:@""];
    toggle.target = self;
    toggle.tag = UW_CMD_TOGGLE_WINDOW;
    [menu addItem:toggle];

    NSMenuItem *pin = [[NSMenuItem alloc]
        initWithTitle:@"Pin on Top"
               action:@selector(menuAction:)
        keyEquivalent:@""];
    pin.target = self;
    pin.tag = UW_CMD_TOGGLE_PIN;
    pin.state = st.pinned ? NSControlStateValueOn : NSControlStateValueOff;
    [menu addItem:pin];

    NSMenuItem *snapParent = [[NSMenuItem alloc] initWithTitle:@"Snap to Corner" action:nil keyEquivalent:@""];
    NSMenu *snapMenu = [[NSMenu alloc] initWithTitle:@"Snap to Corner"];
    struct { NSString *title; int tag; } corners[4] = {
        { @"Top Right", UW_CMD_SNAP_TR },
        { @"Bottom Right", UW_CMD_SNAP_BR },
        { @"Top Left", UW_CMD_SNAP_TL },
        { @"Bottom Left", UW_CMD_SNAP_BL },
    };
    for (int i = 0; i < 4; i++) {
        NSMenuItem *ci = [[NSMenuItem alloc] initWithTitle:corners[i].title action:@selector(menuAction:) keyEquivalent:@""];
        ci.target = self;
        ci.tag = corners[i].tag;
        [snapMenu addItem:ci];
    }
    [snapParent setSubmenu:snapMenu];
    [menu addItem:snapParent];

    [menu addItem:[NSMenuItem separatorItem]];

    NSMenuItem *ref = [[NSMenuItem alloc] initWithTitle:@"Refresh Now" action:@selector(menuAction:) keyEquivalent:@""];
    ref.target = self;
    ref.tag = UW_CMD_REFRESH;
    [menu addItem:ref];

    NSMenuItem *acp = [[NSMenuItem alloc] initWithTitle:@"Discover Agents (ACP)" action:@selector(menuAction:) keyEquivalent:@""];
    acp.target = self;
    acp.tag = UW_CMD_DISCOVER_ACP;
    [menu addItem:acp];

    const char *uStatus = st.updater_status ? st.updater_status : "idle";
    if (strcmp(uStatus, "available") == 0 && st.latest_version && st.latest_version[0] != '\0') {
        NSString *lbl = [NSString stringWithFormat:@"Update to v%s…", st.latest_version];
        NSMenuItem *upd = [[NSMenuItem alloc] initWithTitle:lbl action:@selector(menuAction:) keyEquivalent:@""];
        upd.target = self;
        upd.tag = UW_CMD_UPDATE_ACTION;
        [menu addItem:upd];
    } else {
        BOOL checking = strcmp(uStatus, "checking") == 0;
        BOOL busy = checking || strcmp(uStatus, "downloading") == 0 || strcmp(uStatus, "applying") == 0;
        NSMenuItem *chk = [[NSMenuItem alloc]
            initWithTitle:(checking ? @"Checking for Updates…" : @"Check for Updates")
                   action:(busy ? nil : @selector(menuAction:))
            keyEquivalent:@""];
        chk.target = self;
        chk.tag = UW_CMD_CHECK_UPDATES;
        chk.enabled = !busy;
        [menu addItem:chk];
    }

    [menu addItem:[NSMenuItem separatorItem]];

    NSMenuItem *quit = [[NSMenuItem alloc] initWithTitle:@"Quit Usage Watch" action:@selector(menuAction:) keyEquivalent:@""];
    quit.target = self;
    quit.tag = UW_CMD_QUIT;
    [menu addItem:quit];

    self.statusItem.menu = menu;
    [self.statusItem.button performClick:nil];
    self.statusItem.menu = nil;
}

- (void)menuAction:(NSMenuItem *)item {
    if (self.callbacks.on_tray_command) {
        self.callbacks.on_tray_command(self.callbacks.ctx, (int32_t)item.tag);
    }
}

// WKScriptMessageHandler
- (void)userContentController:(WKUserContentController *)userContentController
      didReceiveScriptMessage:(WKScriptMessage *)message {
    (void)userContentController;
    if (!self.callbacks.on_web_message) return;
    if ([message.body isKindOfClass:[NSString class]]) {
        const char *utf8 = [(NSString *)message.body UTF8String];
        if (utf8) {
            self.callbacks.on_web_message(self.callbacks.ctx, utf8);
        }
    }
}

// WKNavigationDelegate
- (void)webView:(WKWebView *)webView didFinishNavigation:(WKNavigation *)navigation {
    (void)webView;
    (void)navigation;
    if (self.callbacks.on_ready) {
        self.callbacks.on_ready(self.callbacks.ctx);
    }
}

- (void)webView:(WKWebView *)webView
decidePolicyForNavigationAction:(WKNavigationAction *)navigationAction
                decisionHandler:(void (^)(WKNavigationActionPolicy))decisionHandler {
    (void)webView;
    NSURL *url = navigationAction.request.URL;
    NSString *scheme = url.scheme.lowercaseString;
    if ([url.absoluteString isEqualToString:@"usagewatch://app/donate"]) {
        decisionHandler(WKNavigationActionPolicyCancel);
        NSAlert *sheet = [[NSAlert alloc] init];
        sheet.messageText = @"Buy me a coffee - Ko-fi";
        [sheet addButtonWithTitle:@"Close"];
        WKWebView *checkout = [[WKWebView alloc] initWithFrame:NSMakeRect(0, 0, 370, 485)
            configuration:[[WKWebViewConfiguration alloc] init]];
        checkout.pageZoom = 0.88;
        [checkout loadRequest:[NSURLRequest requestWithURL:[NSURL URLWithString:@"https://ko-fi.com/bil8l/?hidefeed=true&widget=true&embed=true"]]];
        sheet.accessoryView = checkout;
        [sheet beginSheetModalForWindow:self.window completionHandler:nil];
        return;
    }
    if ([scheme isEqualToString:@"usagewatch"]) {
        decisionHandler(WKNavigationActionPolicyAllow);
        return;
    }
    if ([scheme isEqualToString:@"https"] || [scheme isEqualToString:@"http"]) {
        [[NSWorkspace sharedWorkspace] openURL:url];
    }
    decisionHandler(WKNavigationActionPolicyCancel);
}

- (WKWebView *)webView:(WKWebView *)webView
createWebViewWithConfiguration:(WKWebViewConfiguration *)configuration
           forNavigationAction:(WKNavigationAction *)navigationAction
                windowFeatures:(WKWindowFeatures *)windowFeatures {
    (void)webView;
    (void)configuration;
    (void)windowFeatures;
    NSURL *url = navigationAction.request.URL;
    NSString *scheme = url.scheme.lowercaseString;
    if ([scheme isEqualToString:@"https"] || [scheme isEqualToString:@"http"]) {
        [[NSWorkspace sharedWorkspace] openURL:url];
    }
    return nil;
}

- (void)webViewWebContentProcessDidTerminate:(WKWebView *)webView {
    (void)webView;
    if (self.callbacks.on_process_failed) {
        self.callbacks.on_process_failed(self.callbacks.ctx, 1);
    }
}

#ifdef UW_SPARKLE_LAB
- (void)applicationWillTerminate:(NSNotification *)notification {
    if (!self.isQuitting && self.callbacks.on_before_quit) {
        self.isQuitting = YES;
        self.callbacks.on_before_quit(self.callbacks.ctx);
    }
}
#endif

- (BOOL)applicationShouldHandleReopen:(NSApplication *)sender hasVisibleWindows:(BOOL)flag {
    (void)sender;
    (void)flag;
    [self showAndFocus];
    return YES;
}

@end

// ---------------------------------------------------------------------------
// C FFI Exports called from Rust (`src/platform/macos/window.rs`)
// ---------------------------------------------------------------------------

void *uw_macos_create_window(
    UWDipRect bounds,
    bool pinned,
    double opacity,
    bool is_light,
    bool devtools,
    const char *preload_js,
    const uint8_t *initial_icon_rgba,
    int32_t icon_px_size,
    UWMacCallbacks callbacks
) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];

        UWMacController *ctrl = [[UWMacController alloc] init];
        ctrl.callbacks = callbacks;
        ctrl.isLight = is_light ? YES : NO;
        [NSApp setDelegate:ctrl];
        [ctrl setupEditMenu];

        UWDipRect clamped = uw_macos_clamp_bounds(bounds);
        NSRect frame = dip_to_nsrect(clamped);

        UWBorderlessWindow *win = [[UWBorderlessWindow alloc]
            initWithContentRect:frame
                      styleMask:(NSWindowStyleMaskBorderless | NSWindowStyleMaskResizable)
                        backing:NSBackingStoreBuffered
                          defer:NO];
        win.title = @"Usage Watch";
        win.minSize = NSMakeSize(UW_MIN_WIDTH, UW_MIN_HEIGHT);
        win.opaque = NO;
        win.backgroundColor = [NSColor clearColor];
        win.hasShadow = YES;
        win.movableByWindowBackground = NO;
        win.releasedWhenClosed = NO;
        win.alphaValue = opacity < 0.2 ? 0.2 : (opacity > 1.0 ? 1.0 : opacity);
        win.delegate = ctrl;

        NSView *content = win.contentView;
        content.wantsLayer = YES;
        content.layer.cornerRadius = 12.0;
        content.layer.masksToBounds = YES;

        ctrl.window = win;
        [ctrl setThemeLight:is_light ? YES : NO];
        [ctrl setPinned:pinned ? YES : NO];

        // Configure WKWebView with custom asset scheme and preload script
        WKWebViewConfiguration *cfg = [[WKWebViewConfiguration alloc] init];
        UWAssetSchemeHandler *schemeHandler = [[UWAssetSchemeHandler alloc] init];
        [cfg setURLSchemeHandler:schemeHandler forURLScheme:@"usagewatch"];

        WKUserContentController *ucc = [[WKUserContentController alloc] init];
        if (preload_js) {
            NSString *jsStr = [NSString stringWithUTF8String:preload_js];
            WKUserScript *script = [[WKUserScript alloc]
                  initWithSource:jsStr
                   injectionTime:WKUserScriptInjectionTimeAtDocumentStart
                forMainFrameOnly:YES];
            [ucc addUserScript:script];
        }
        [ucc addScriptMessageHandler:ctrl name:@"usageWatch"];
        cfg.userContentController = ucc;

        if (devtools) {
            [cfg.preferences setValue:@YES forKey:@"developerExtrasEnabled"];
        }

        WKWebView *wv = [[WKWebView alloc] initWithFrame:content.bounds configuration:cfg];
        wv.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
        wv.navigationDelegate = ctrl;
        wv.UIDelegate = ctrl;
        [wv setValue:@NO forKey:@"drawsBackground"];
        if (devtools) {
            if ([wv respondsToSelector:@selector(setInspectable:)]) {
                [wv setValue:@YES forKey:@"inspectable"];
            }
        }
        [content addSubview:wv];
        ctrl.webView = wv;

        // Menu Bar Status Item
        NSStatusItem *statusItem = [[NSStatusBar systemStatusBar] statusItemWithLength:NSSquareStatusItemLength];
        if (statusItem.button) {
            statusItem.button.image = image_from_rgba(initial_icon_rgba, icon_px_size, 18.0);
            statusItem.button.toolTip = @"Usage Watch";
            statusItem.button.target = ctrl;
            statusItem.button.action = @selector(statusItemClicked:);
            [statusItem.button sendActionOn:(NSEventMaskLeftMouseUp | NSEventMaskRightMouseUp)];
        }
        ctrl.statusItem = statusItem;

        // Navigate to embedded index.html
        NSURL *entry = [NSURL URLWithString:@"usagewatch://app/index.html"];
        [wv loadRequest:[NSURLRequest requestWithURL:entry]];

        return (__bridge_retained void *)ctrl;
    }
}

void uw_macos_post_ui_task(void *task_ptr) {
    dispatch_async(dispatch_get_main_queue(), ^{
        uw_rust_run_ui_task(task_ptr);
    });
}

void uw_macos_show_and_focus(void *handle) {
    if (!handle) return;
    UWMacController *ctrl = (__bridge UWMacController *)handle;
    [ctrl showAndFocus];
}

void uw_macos_hide(void *handle) {
    if (!handle) return;
    UWMacController *ctrl = (__bridge UWMacController *)handle;
    [ctrl hideWindow];
}

bool uw_macos_is_visible(void *handle) {
    if (!handle) return false;
    UWMacController *ctrl = (__bridge UWMacController *)handle;
    return ctrl.window.isVisible ? true : false;
}

void uw_macos_set_pinned(void *handle, bool pinned) {
    if (!handle) return;
    UWMacController *ctrl = (__bridge UWMacController *)handle;
    [ctrl setPinned:pinned ? YES : NO];
}

void uw_macos_set_opacity(void *handle, double opacity) {
    if (!handle) return;
    UWMacController *ctrl = (__bridge UWMacController *)handle;
    double clamped = opacity < 0.2 ? 0.2 : (opacity > 1.0 ? 1.0 : opacity);
    ctrl.window.alphaValue = clamped;
}

void uw_macos_set_theme_bg(void *handle, bool is_light) {
    if (!handle) return;
    UWMacController *ctrl = (__bridge UWMacController *)handle;
    [ctrl setThemeLight:is_light ? YES : NO];
}

void uw_macos_snap_corner(void *handle, const char *corner) {
    if (!handle) return;
    UWMacController *ctrl = (__bridge UWMacController *)handle;
    [ctrl snapToCorner:corner];
}

void uw_macos_fit_height(void *handle, int32_t desired, bool is_auto, bool instant, bool auto_fit_enabled) {
    if (!handle) return;
    UWMacController *ctrl = (__bridge UWMacController *)handle;
    [ctrl fitToHeight:desired autoFlag:is_auto ? YES : NO instant:instant ? YES : NO autoFitEnabled:auto_fit_enabled ? YES : NO];
}

void uw_macos_start_drag(void *handle) {
    if (!handle) return;
    UWMacController *ctrl = (__bridge UWMacController *)handle;
    [ctrl startDrag];
}

void uw_macos_start_resize(void *handle, const char *edge) {
    if (!handle) return;
    UWMacController *ctrl = (__bridge UWMacController *)handle;
    [ctrl startResizeEdge:edge];
}

void uw_macos_update_tray(void *handle, const uint8_t *rgba, int32_t px_size, const char *tooltip) {
    if (!handle) return;
    UWMacController *ctrl = (__bridge UWMacController *)handle;
    if (ctrl.statusItem.button) {
        if (rgba && px_size > 0) {
            ctrl.statusItem.button.image = image_from_rgba(rgba, px_size, 18.0);
        }
        if (tooltip) {
            ctrl.statusItem.button.toolTip = [NSString stringWithUTF8String:tooltip];
        }
    }
}

void uw_macos_show_notification(void *handle, const char *title, const char *body) {
    (void)handle;
    @autoreleasepool {
        NSString *t = title ? [NSString stringWithUTF8String:title] : @"Usage Watch";
        NSString *b = body ? [NSString stringWithUTF8String:body] : @"";
        // Escape for AppleScript display notification (works cleanly with or without bundle identifier)
        NSString *et = [[t stringByReplacingOccurrencesOfString:@"\\" withString:@"\\\\"]
                           stringByReplacingOccurrencesOfString:@"\"" withString:@"\\\""];
        NSString *eb = [[b stringByReplacingOccurrencesOfString:@"\\" withString:@"\\\\"]
                           stringByReplacingOccurrencesOfString:@"\"" withString:@"\\\""];
        NSString *script = [NSString stringWithFormat:@"display notification \"%@\" with title \"%@\"", eb, et];
        NSTask *task = [[NSTask alloc] init];
        task.launchPath = @"/usr/bin/osascript";
        task.arguments = @[@"-e", script];
        @try {
            [task launch];
        } @catch (NSException *ex) {
            (void)ex;
        }
    }
}

void uw_macos_post_web_json(void *handle, const char *json_str) {
    if (!handle || !json_str) return;
    UWMacController *ctrl = (__bridge UWMacController *)handle;
    NSString *js = [NSString stringWithFormat:@"window.__uwReceive && window.__uwReceive(%s);", json_str];
    [ctrl.webView evaluateJavaScript:js completionHandler:nil];
}

void uw_macos_reload_webview(void *handle) {
    if (!handle) return;
    UWMacController *ctrl = (__bridge UWMacController *)handle;
    NSURL *entry = [NSURL URLWithString:@"usagewatch://app/index.html"];
    [ctrl.webView loadRequest:[NSURLRequest requestWithURL:entry]];
}

void uw_macos_quit(void *handle) {
    if (!handle) return;
    UWMacController *ctrl = (__bridge UWMacController *)handle;
    if (ctrl.isQuitting) return;
    ctrl.isQuitting = YES;
    [ctrl cancelResizeAnim];
    if (ctrl.saveBoundsTimer) {
        [ctrl.saveBoundsTimer invalidate];
        ctrl.saveBoundsTimer = nil;
    }
    if (ctrl.callbacks.on_before_quit) {
        ctrl.callbacks.on_before_quit(ctrl.callbacks.ctx);
    }
    if (ctrl.statusItem) {
        [[NSStatusBar systemStatusBar] removeStatusItem:ctrl.statusItem];
        ctrl.statusItem = nil;
    }
    [ctrl.window close];
    [NSApp stop:nil];
    // Post a dummy event so [NSApp run] exits immediately
    NSEvent *ev = [NSEvent otherEventWithType:NSEventTypeApplicationDefined
                                     location:NSMakePoint(0, 0)
                                modifierFlags:0
                                    timestamp:0
                                 windowNumber:0
                                      context:nil
                                      subtype:0
                                        data1:0
                                        data2:0];
    [NSApp postEvent:ev atStart:YES];
}

void uw_macos_run_loop(void) {
    @autoreleasepool {
        [NSApp run];
    }
}

void uw_macos_show_error_box(const char *title, const char *text) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        NSAlert *alert = [[NSAlert alloc] init];
        alert.alertStyle = NSAlertStyleCritical;
        alert.messageText = title ? [NSString stringWithUTF8String:title] : @"Usage Watch";
        alert.informativeText = text ? [NSString stringWithUTF8String:text] : @"";
        [alert runModal];
    }
}

// ---------------------------------------------------------------------------
// Native FSEvents Directory Watcher
// ---------------------------------------------------------------------------

typedef void (*UWFSEventCb)(void *ctx, const char *path);

typedef struct {
    FSEventStreamRef stream;
    dispatch_queue_t queue;
    UWFSEventCb cb;
    void *ctx;
} UWMacWatcher;

static void fsevents_callback(
    ConstFSEventStreamRef streamRef,
    void *clientCallBackInfo,
    size_t numEvents,
    void *eventPaths,
    const FSEventStreamEventFlags eventFlags[],
    const FSEventStreamEventId eventIds[]
) {
    (void)streamRef;
    (void)eventFlags;
    (void)eventIds;
    UWMacWatcher *w = (UWMacWatcher *)clientCallBackInfo;
    if (!w || !w->cb) return;
    char **paths = (char **)eventPaths;
    for (size_t i = 0; i < numEvents; i++) {
        if (paths[i]) {
            w->cb(w->ctx, paths[i]);
        }
    }
}

void *uw_macos_watch_dir(const char *dir_path, UWFSEventCb cb, void *ctx) {
    if (!dir_path || !cb) return NULL;
    UWMacWatcher *w = (UWMacWatcher *)calloc(1, sizeof(UWMacWatcher));
    if (!w) return NULL;
    w->cb = cb;
    w->ctx = ctx;

    CFStringRef cfPath = CFStringCreateWithCString(NULL, dir_path, kCFStringEncodingUTF8);
    if (!cfPath) {
        free(w);
        return NULL;
    }
    CFArrayRef pathsToWatch = CFArrayCreate(NULL, (const void **)&cfPath, 1, &kCFTypeArrayCallBacks);
    CFRelease(cfPath);

    FSEventStreamContext fsc = {0, w, NULL, NULL, NULL};
    FSEventStreamCreateFlags flags = kFSEventStreamCreateFlagFileEvents | kFSEventStreamCreateFlagNoDefer;
    w->stream = FSEventStreamCreate(
        NULL,
        fsevents_callback,
        &fsc,
        pathsToWatch,
        kFSEventStreamEventIdSinceNow,
        0.08,
        flags
    );
    CFRelease(pathsToWatch);

    if (!w->stream) {
        free(w);
        return NULL;
    }
    w->queue = dispatch_queue_create("com.usagewatch.fsevents", DISPATCH_QUEUE_SERIAL);
    FSEventStreamSetDispatchQueue(w->stream, w->queue);
    if (!FSEventStreamStart(w->stream)) {
        FSEventStreamInvalidate(w->stream);
        FSEventStreamRelease(w->stream);
        free(w);
        return NULL;
    }
    return w;
}

void uw_macos_unwatch_dir(void *watcher_ptr) {
    if (!watcher_ptr) return;
    UWMacWatcher *w = (UWMacWatcher *)watcher_ptr;
    if (w->stream) {
        FSEventStreamStop(w->stream);
        FSEventStreamInvalidate(w->stream);
        FSEventStreamRelease(w->stream);
        w->stream = NULL;
    }
    if (w->queue) {
        dispatch_sync(w->queue, ^{});
        w->queue = nil;
    }
    free(w);
}
