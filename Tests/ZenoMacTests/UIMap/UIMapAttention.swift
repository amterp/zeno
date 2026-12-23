import AppKit
import ZenoRenderer

@testable import ZenoMac

extension MapScreen {
  static let attentionScreens: [MapScreen] =
    bannerScreens + bannerReplyScreens + zenoBannerScreens + bannerStackScreens
    + cardScreens + cardReplyScreens + cardPlaceScreens
    + problemScreens + problemAreaScreens + noticeScreens
}
