// Compiled only in the local lab. Keep AppKit and Sparkle on the main thread.
#import <Sparkle/Sparkle.h>
#include <stdbool.h>
#import "sparkle_test_driver.h"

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
    if (error) NSLog(@"Lab Sparkle result: %@", error);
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

static SPUStandardUpdaterController *labController;
static UWSparkleDelegate *labDelegate;
static SPUUpdater *labUpdater;
static UWTestDriver *testDriver;

void uw_sparkle_start(bool automatic) {
    NSCAssert(NSThread.isMainThread, @"Sparkle requires the main thread");
    NSBundle *bundle = NSBundle.mainBundle;
    NSURL *url = [NSURL URLWithString:[bundle objectForInfoDictionaryKey:@"SUFeedURL"] ?: @""];
    if (![bundle.bundleIdentifier isEqualToString:@"com.usagewatch.sparkle-lab"] ||
        ![url.host isEqualToString:@"127.0.0.1"] || ![url.scheme isEqualToString:@"http"]) {
        uw_sparkle_status(3);
        return;
    }
    labDelegate = [UWSparkleDelegate new];
    if ([[bundle objectForInfoDictionaryKey:@"UWTestDriver"] boolValue]) {
        testDriver = [UWTestDriver new];
        labUpdater = [[SPUUpdater alloc] initWithHostBundle:bundle applicationBundle:bundle
            userDriver:testDriver delegate:labDelegate];
    } else {
        labController = [[SPUStandardUpdaterController alloc] initWithStartingUpdater:NO
            updaterDelegate:labDelegate userDriverDelegate:nil];
        labUpdater = labController.updater;
    }
    SPUUpdater *updater = labUpdater;
    [updater clearFeedURLFromUserDefaults];
    if (updater.automaticallyChecksForUpdates != automatic) {
        updater.automaticallyChecksForUpdates = automatic;
    }
    NSError *error = nil;
    if (![updater startUpdater:&error]) {
        NSLog(@"Usage Watch Sparkle startup failed: %@", error.localizedDescription);
        labUpdater = nil;
        labController = nil;
        uw_sparkle_status(3);
        return;
    }
    uw_sparkle_status(0);
    if (testDriver) [updater checkForUpdates];
    else if (automatic) [updater checkForUpdatesInBackground];
}

void uw_sparkle_check(void) {
    if (!labUpdater) {
        uw_sparkle_status(3);
    } else if (labUpdater.canCheckForUpdates) {
        uw_sparkle_status(1);
        [labUpdater checkForUpdates];
    }
}

void uw_sparkle_set_automatic(bool enabled) {
    labUpdater.automaticallyChecksForUpdates = enabled;
}
