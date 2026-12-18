// Keep AppKit and Sparkle on the main thread.
#import <Sparkle/Sparkle.h>
#include <stdbool.h>
#ifdef UW_SPARKLE_LAB
#import "sparkle_test_driver.h"
#endif

extern void uw_sparkle_status(int32_t code);

// Sparkle's installer can wrap a signature failure in nested installation
// errors, including multiple causes when the Developer ID fallback also fails.
static BOOL hasValidationFailure(NSError *error, NSUInteger depth) {
    if (![error isKindOfClass:NSError.class] || depth > 8) return NO;
    if ([error.domain isEqualToString:SUSparkleErrorDomain] &&
        (error.code == SUSignatureError || error.code == SUValidationError)) return YES;
    if (hasValidationFailure(error.userInfo[NSUnderlyingErrorKey], depth + 1)) return YES;
    NSArray *causes = error.userInfo[NSMultipleUnderlyingErrorsKey];
    if ([causes isKindOfClass:NSArray.class]) {
        for (NSError *cause in causes) {
            if (hasValidationFailure(cause, depth + 1)) return YES;
        }
    }
    return NO;
}

@interface UWSparkleDelegate : NSObject <SPUUpdaterDelegate>
@end

@implementation UWSparkleDelegate
- (void)updater:(SPUUpdater *)updater didFinishUpdateCycleForUpdateCheck:(SPUUpdateCheck)check error:(NSError *)error {
#ifdef UW_SPARKLE_LAB
    if (error) NSLog(@"Lab Sparkle result: %@", error);
#endif
    if (!error) {
        uw_sparkle_status(0);
    } else if ([error.domain isEqualToString:SUSparkleErrorDomain] && error.code == SUNoUpdateError) {
        uw_sparkle_status(2);
    } else if ([error.domain isEqualToString:SUSparkleErrorDomain] && error.code == SUInstallationCanceledError) {
        uw_sparkle_status(0);
    } else if (hasValidationFailure(error, 0)) {
        uw_sparkle_status(5);
    } else {
        NSLog(@"Usage Watch Sparkle check failed: %@ (%ld)", error.domain, (long)error.code);
        uw_sparkle_status(4);
    }
}
@end

static SPUStandardUpdaterController *standardController;
static UWSparkleDelegate *sparkleDelegate;
static SPUUpdater *sparkleUpdater;
#ifdef UW_SPARKLE_LAB
static UWTestDriver *testDriver;
#endif

static bool automaticChecks;

static void startSparkle(bool automatic, bool backgroundCheck) {
    NSCAssert(NSThread.isMainThread, @"Sparkle requires the main thread");
    NSBundle *bundle = NSBundle.mainBundle;
    NSURL *url = [NSURL URLWithString:[bundle objectForInfoDictionaryKey:@"SUFeedURL"] ?: @""];
#ifdef UW_SPARKLE_LAB
    if (![bundle.bundleIdentifier isEqualToString:@"com.usagewatch.sparkle-lab"] ||
        ![url.host isEqualToString:@"127.0.0.1"] || ![url.scheme isEqualToString:@"http"]) {
#else
    if (![bundle.bundleIdentifier isEqualToString:@"com.usagewatch.app"] ||
        ![url.absoluteString isEqualToString:@"https://github.com/Bil8l/usage-watch/releases/latest/download/appcast.xml"] ||
        [bundle.bundlePath hasPrefix:@"/Volumes/"] || [bundle.bundlePath containsString:@"/AppTranslocation/"]) {
#endif
        uw_sparkle_status(3);
        return;
    }
    sparkleDelegate = [UWSparkleDelegate new];
#ifdef UW_SPARKLE_LAB
    if ([[bundle objectForInfoDictionaryKey:@"UWTestDriver"] boolValue]) {
        testDriver = [UWTestDriver new];
        sparkleUpdater = [[SPUUpdater alloc] initWithHostBundle:bundle applicationBundle:bundle
            userDriver:testDriver delegate:sparkleDelegate];
    } else
#endif
    {
        standardController = [[SPUStandardUpdaterController alloc] initWithStartingUpdater:NO
            updaterDelegate:sparkleDelegate userDriverDelegate:nil];
        sparkleUpdater = standardController.updater;
    }
    SPUUpdater *updater = sparkleUpdater;
    [updater clearFeedURLFromUserDefaults];
    if (updater.automaticallyChecksForUpdates != automatic) {
        updater.automaticallyChecksForUpdates = automatic;
    }
    NSError *error = nil;
    if (![updater startUpdater:&error]) {
        NSLog(@"Usage Watch Sparkle startup failed: %@", error.localizedDescription);
        sparkleUpdater = nil;
        standardController = nil;
        uw_sparkle_status(3);
        return;
    }
    uw_sparkle_status(0);
#ifdef UW_SPARKLE_LAB
    if (testDriver) { [updater checkForUpdates]; return; }
#endif
    if (automatic && backgroundCheck) [updater checkForUpdatesInBackground];
}

void uw_sparkle_start(bool automatic) {
    automaticChecks = automatic;
    startSparkle(automatic, true);
}

void uw_sparkle_check(void) {
    if (!sparkleUpdater) startSparkle(automaticChecks, false);
    if (sparkleUpdater.canCheckForUpdates) {
        uw_sparkle_status(1);
        [sparkleUpdater checkForUpdates];
    }
}

void uw_sparkle_set_automatic(bool enabled) {
    automaticChecks = enabled;
    sparkleUpdater.automaticallyChecksForUpdates = enabled;
}
