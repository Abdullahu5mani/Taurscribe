#import <AVFoundation/AVFoundation.h>
#import <dispatch/dispatch.h>

// Strongly reference the framework's class and media-type constant. Runtime
// class lookup must not turn an unavailable class into "not determined".
int taurscribe_microphone_authorization(void) {
    return (int)[AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio];
}

// Called on a blocking worker, never the application/main thread. Permission
// requests must work even when there is no usable or connected input device.
int taurscribe_request_microphone_authorization(void) {
    AVAuthorizationStatus status = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio];
    if (status != AVAuthorizationStatusNotDetermined) return (int)status;

    dispatch_semaphore_t answered = dispatch_semaphore_create(0);
    [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio completionHandler:^(BOOL granted) {
        (void)granted;
        dispatch_semaphore_signal(answered);
    }];
    // The retained completion block keeps the semaphore alive after a timeout.
    dispatch_semaphore_wait(answered, dispatch_time(DISPATCH_TIME_NOW, 60 * NSEC_PER_SEC));
    return (int)[AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio];
}
