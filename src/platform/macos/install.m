// Runs on the main thread before acquiring the instance lock or starting Sparkle.
static void showInstallProblem(NSURL *location, NSString *message) {
    NSAlert *alert = [NSAlert new];
    alert.messageText = @"Open Usage Watch from Applications";
    alert.informativeText = message;
    [alert addButtonWithTitle:@"Show in Finder"];
    [alert addButtonWithTitle:@"Cancel"];
    if ([alert runModal] == NSAlertFirstButtonReturn) {
        [[NSWorkspace sharedWorkspace] activateFileViewerSelectingURLs:@[location]];
    }
}

void uw_offer_install(void) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        [NSApp activateIgnoringOtherApps:YES];
        NSFileManager *fm = NSFileManager.defaultManager;
        NSURL *source = NSBundle.mainBundle.bundleURL;
        NSURL *folder = [NSURL fileURLWithPath:@"/Applications" isDirectory:YES];
        NSURL *target = [folder URLByAppendingPathComponent:@"UsageWatch.app"];
        if ([fm fileExistsAtPath:target.path]) {
            showInstallProblem(target, @"Usage Watch is already installed. Open the existing copy, or replace it in Finder.");
            return;
        }

        NSAlert *alert = [NSAlert new];
        alert.messageText = @"Install Usage Watch?";
        alert.informativeText = @"Copy Usage Watch to Applications and open it there to enable automatic updates.";
        [alert addButtonWithTitle:@"Install"];
        [alert addButtonWithTitle:@"Cancel"];
        if ([alert runModal] != NSAlertFirstButtonReturn) return;

        // Stage on the destination volume. Never overwrite another copy or change quarantine.
        NSError *error = nil;
        NSURL *stage = [fm URLForDirectory:NSItemReplacementDirectory
                                  inDomain:NSUserDomainMask appropriateForURL:folder
                                    create:YES error:&error];
        NSURL *copy = [stage URLByAppendingPathComponent:@"UsageWatch.app"];
        BOOL installed = stage && [fm copyItemAtURL:source toURL:copy error:&error]
                               && [fm moveItemAtURL:copy toURL:target error:&error];
        if (stage) [fm removeItemAtURL:stage error:nil];
        if (!installed) {
            showInstallProblem(source, error.localizedDescription ?: @"Drag Usage Watch into Applications in Finder.");
            return;
        }

        NSWorkspaceOpenConfiguration *config = [NSWorkspaceOpenConfiguration configuration];
        config.createsNewApplicationInstance = YES;
        // Let Launch Services perform the normal first-open checks on the installed bundle.
        [[NSWorkspace sharedWorkspace] openApplicationAtURL:target configuration:config
            completionHandler:^(NSRunningApplication *app, NSError *failure) {
                dispatch_async(dispatch_get_main_queue(), ^{
                    if (!app || failure) {
                        showInstallProblem(target, @"Usage Watch was installed. Open it from Applications to finish setup.");
                    } else if ([source.path hasPrefix:@"/Volumes/Usage Watch "] &&
                               [source.lastPathComponent isEqualToString:@"UsageWatch.app"]) {
                        NSURL *volume = source.URLByDeletingLastPathComponent;
                        NSNumber *readOnly = nil;
                        if (volume.pathComponents.count == 3 &&
                            [volume getResourceValue:&readOnly forKey:NSURLVolumeIsReadOnlyKey error:nil] &&
                            readOnly.boolValue) {
                            [[NSWorkspace sharedWorkspace] unmountAndEjectDeviceAtURL:volume error:nil];
                        }
                    }
                    [NSApp stop:nil];
                    [NSApp postEvent:[NSEvent otherEventWithType:NSEventTypeApplicationDefined
                        location:NSZeroPoint modifierFlags:0 timestamp:0 windowNumber:0
                        context:nil subtype:0 data1:0 data2:0] atStart:NO];
                });
            }];
        [NSApp run];
    }
}
