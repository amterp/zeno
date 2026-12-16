import Foundation
import Testing

@MainActor
@Test("a wait does not give up for time the main thread spent on other work")
func aBusyMainThreadDoesNotUseUpAWait() async {
  var looks = 0
  var arrived = false
  await until("what the main queue delivers after the stall", within: 0.3) {
    looks += 1
    if looks == 1 {
      DispatchQueue.main.async { arrived = true }
      Thread.sleep(forTimeInterval: 0.4)
    }
    return arrived
  }
  #expect(arrived)
}
