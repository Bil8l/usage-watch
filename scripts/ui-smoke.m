// Included only in the smoke build. WK snapshots need no desktop capture permission.
void uw_test_snapshot(const char *name) {
    UWMacController *controller = (UWMacController *)NSApp.delegate;
    NSString *path = [NSString stringWithUTF8String:name];
    [controller.webView takeSnapshotWithConfiguration:nil completionHandler:^(NSImage *image, NSError *error) {
        NSBitmapImageRep *bitmap = [NSBitmapImageRep imageRepWithData:image.TIFFRepresentation];
        NSData *png = [bitmap representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
        if (![png writeToFile:path atomically:YES]) {
            NSLog(@"Snapshot failed: %@", error);
            exit(1);
        }
    }];
}
