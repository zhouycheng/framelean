#import <Foundation/Foundation.h>
#import <Vision/Vision.h>

// The caller keeps the RGBA bytes alive for this synchronous request.
uint32_t framelean_classify(const uint8_t *rgba, size_t side, uint32_t orientation,
                            char *label, size_t capacity, float *confidence) {
    @autoreleasepool {
        CGColorSpaceRef color = CGColorSpaceCreateDeviceRGB();
        if (!color) return 0;
        CGContextRef context = CGBitmapContextCreate((void *)rgba, side, side, 8, side * 4,
                                                     color, (CGBitmapInfo)kCGImageAlphaNoneSkipLast);
        CGColorSpaceRelease(color);
        if (!context) return 0;
        CGImageRef image = CGBitmapContextCreateImage(context);
        CGContextRelease(context);
        if (!image) return 0;
        VNImageRequestHandler *handler = [[VNImageRequestHandler alloc]
            initWithCGImage:image orientation:orientation options:@{}];
        CGImageRelease(image);
        VNClassifyImageRequest *request = [VNClassifyImageRequest new];
        request.preferBackgroundProcessing = YES;
        if (![handler performRequests:@[request] error:nil]) return 0;
        VNClassificationObservation *best = request.results.firstObject;
        if (![best.identifier getCString:label maxLength:capacity encoding:NSUTF8StringEncoding]) {
            return 0;
        }
        *confidence = best.confidence;
        return (uint32_t)request.revision;
    }
}
