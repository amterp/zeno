// Keeps every window of the test process off the screen, and the keyboard with whoever is using
// this Mac. Tests make real windows and run code that shows them, raises sheets over them and
// brings the app forward, and each of those would land on top of the person's work.
//
// Replaced on AppKit's classes as the bundle loads rather than in each test, so that a test written
// later is covered. A window asked to show says it is visible and a sheet is attached to its host,
// so code that asks still runs as it would. Nothing here becomes key.
//
// `ZENO_GUI_TESTS=1` leaves AppKit alone, for the tests that need a real window. A test that
// installs `HeadlessIntercepts` in a process of its own puts its stand-ins over these.
//
// It is Objective-C because Swift runs no code when a bundle loads.
#import <AppKit/AppKit.h>
#import <objc/runtime.h>

static IMP replace(Class type, SEL name, id with) {
  Method method = class_getInstanceMethod(type, name);
  if (!method) {
    fprintf(stderr, "%s has no %s, so nothing would keep a test's window off the screen\n",
            class_getName(type), sel_getName(name));
    abort();
  }
  return method_setImplementation(method, imp_implementationWithBlock(with));
}

static char shownKey, sheetsKey, hostKey, endedKey;

static void setShown(NSWindow *window, BOOL shown) {
  objc_setAssociatedObject(window, &shownKey, shown ? @YES : nil, OBJC_ASSOCIATION_RETAIN);
}

static NSMutableArray<NSWindow *> *sheetsOn(NSWindow *host) {
  NSMutableArray *sheets = objc_getAssociatedObject(host, &sheetsKey);
  if (!sheets) {
    sheets = [NSMutableArray array];
    objc_setAssociatedObject(host, &sheetsKey, sheets, OBJC_ASSOCIATION_RETAIN);
  }
  return sheets;
}

static void begin(NSWindow *host, NSWindow *sheet, void (^ended)(NSModalResponse)) {
  [sheetsOn(host) addObject:sheet];
  objc_setAssociatedObject(sheet, &hostKey, host, OBJC_ASSOCIATION_ASSIGN);
  objc_setAssociatedObject(sheet, &endedKey, ended, OBJC_ASSOCIATION_COPY);
}

static void end(NSWindow *host, NSWindow *sheet, NSModalResponse response) {
  if (![sheetsOn(host) containsObject:sheet]) return;
  NSWindow *held = sheet;
  void (^ended)(NSModalResponse) = objc_getAssociatedObject(held, &endedKey);
  objc_setAssociatedObject(held, &hostKey, nil, OBJC_ASSOCIATION_ASSIGN);
  objc_setAssociatedObject(held, &endedKey, nil, OBJC_ASSOCIATION_COPY);
  [sheetsOn(host) removeObject:held];
  if (ended) ended(response);
}

static void keepOrderingOffScreen(void) {
  Class window = NSWindow.class;
  for (NSString *name in @[ @"makeKeyAndOrderFront:", @"orderFront:", @"orderBack:" ]) {
    replace(window, NSSelectorFromString(name), ^(NSWindow *self, id sender) {
      setShown(self, YES);
    });
  }
  replace(window, @selector(orderFrontRegardless), ^(NSWindow *self) { setShown(self, YES); });
  for (NSString *name in @[ @"makeKeyWindow", @"makeMainWindow" ]) {
    replace(window, NSSelectorFromString(name), ^(NSWindow *self) {});
  }

  SEL order = @selector(orderWindow:relativeTo:);
  __block void (*appKitOrder)(id, SEL, NSWindowOrderingMode, NSInteger);
  appKitOrder =
      (void *)replace(window, order, ^(NSWindow *self, NSWindowOrderingMode place, NSInteger to) {
        setShown(self, place != NSWindowOut);
        if (place == NSWindowOut) appKitOrder(self, order, place, to);
      });
  SEL orderOut = @selector(orderOut:);
  __block void (*appKitOrderOut)(id, SEL, id);
  appKitOrderOut = (void *)replace(window, orderOut, ^(NSWindow *self, id sender) {
    setShown(self, NO);
    appKitOrderOut(self, orderOut, sender);
  });
  SEL close = @selector(close);
  __block void (*appKitClose)(id, SEL);
  appKitClose = (void *)replace(window, close, ^(NSWindow *self) {
    setShown(self, NO);
    appKitClose(self, close);
  });
  replace(window, @selector(isVisible), ^BOOL(NSWindow *self) {
    return objc_getAssociatedObject(self, &shownKey) != nil;
  });
}

/// Of these AppKit shows even the host, and even when the host was not on screen.
static void keepSheetsOffScreen(void) {
  Class window = NSWindow.class;
  for (NSString *name in @[
         @"beginSheet:completionHandler:", @"beginCriticalSheet:completionHandler:"
       ]) {
    replace(window, NSSelectorFromString(name),
            ^(NSWindow *self, NSWindow *sheet, void (^ended)(NSModalResponse)) {
              begin(self, sheet, ended);
            });
  }
  replace(window, @selector(endSheet:), ^(NSWindow *self, NSWindow *sheet) {
    end(self, sheet, NSModalResponseStop);
  });
  replace(window, @selector(endSheet:returnCode:),
          ^(NSWindow *self, NSWindow *sheet, NSModalResponse response) {
            end(self, sheet, response);
          });
  replace(window, @selector(sheets), ^NSArray *(NSWindow *self) { return [sheetsOn(self) copy]; });
  replace(window, @selector(attachedSheet), ^NSWindow *(NSWindow *self) {
    return sheetsOn(self).firstObject;
  });
  replace(window, @selector(sheetParent), ^NSWindow *(NSWindow *self) {
    return objc_getAssociatedObject(self, &hostKey);
  });
  replace(window, @selector(isSheet), ^BOOL(NSWindow *self) {
    return objc_getAssociatedObject(self, &hostKey) != nil;
  });
}

static void keepTheAppBehind(void) {
  Class app = NSApplication.class;
  replace(app, @selector(activateIgnoringOtherApps:), ^(NSApplication *self, BOOL others) {});
  replace(app, @selector(activate), ^(NSApplication *self) {});
  replace(app, @selector(runModalForWindow:), ^NSModalResponse(NSApplication *self, NSWindow *w) {
    return NSModalResponseAbort;
  });
}

static void keepMenusClosed(void) {
  replace(NSMenu.class, @selector(popUpMenuPositioningItem:atLocation:inView:),
          ^BOOL(NSMenu *self, NSMenuItem *item, NSPoint at, NSView *in) { return NO; });
  replace(object_getClass(NSMenu.class), @selector(popUpContextMenu:withEvent:forView:),
          ^(Class self, NSMenu *menu, NSEvent *event, NSView *view) {});
}

__attribute__((constructor)) static void keep_windows_hidden(void) {
  if ([NSProcessInfo.processInfo.environment[@"ZENO_GUI_TESTS"] isEqualToString:@"1"]) return;
  keepOrderingOffScreen();
  keepSheetsOffScreen();
  keepTheAppBehind();
  keepMenusClosed();
}
