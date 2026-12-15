# The release script uses this file to resume an interrupted release and record
# the verified ZIP checksum. The public tap stays frozen while releases are private.
#
# One cask rather than a cask and a formula, because the app and the CLI are one
# artifact: `muster-cli` is a file inside the bundle, built from the same commit
# and signed with the same signature, and a formula would have to download the
# app a second time to get at it.

cask "muster" do
  version "0.34.0"
  # Still 0.33.0's checksum, until the notarized 0.34.0 build gives its own.
  sha256 "bc9532e0aa9274a3f9bb2c11de501e5119542add7fbec5066c30b7b05316aa1a"

  url "https://github.com/amterp/muster/releases/download/v#{version}/Muster-#{version}-arm64.zip"
  name "Muster"
  desc "Native workspace for AI coding agents"
  homepage "https://github.com/amterp/muster"

  livecheck do
    url :url
    strategy :github_latest
  end

  # The version dependency checks the major release. Refuse older Tahoe versions
  # before Homebrew replaces an installed app.
  depends_on macos: :tahoe
  depends_on arch: :arm64

  if MacOS.full_version < "26.4"
    disable! date: "2026-12-03", because: "requires macOS 26.4 or newer"
  end

  # The app and the CLI arrive together, which is the whole reason this is a
  # cask. There is a second `muster` on a Muster user's PATH - the app keeps one
  # in ~/.muster/bin pointing at whichever build is running - and the two do not
  # compete over anything that matters: both find the window through
  # $MUSTER_SOCKET, so either drives the pane it is run in. Which of them a pane
  # finds first depends on the profile that shell loaded, and the only difference
  # it makes is which build answers.
  app "Muster.app"
  binary "#{appdir}/Muster.app/Contents/MacOS/muster-cli", target: "muster"

  # Homebrew matches every copy by bundle ID, including a checkout build.
  # The session daemon outlives the app so agents keep running.
  #
  # The link goes with an ordinary uninstall rather than waiting for `zap`,
  # because once the bundle is gone it points at nothing and the only thing that
  # would have repaired it is the app that just left. Trashed rather than
  # deleted, because brew runs every `delete:` through sudo, existing file or
  # not, and an upgrade is an uninstall: each one asked for a password, and
  # under `muster upgrade` it asked in a tab whose window had already quit.
  # Brew reads this stanza from the version being replaced, so the first
  # upgrade off a release that still says `delete:` asks once more.
  uninstall quit:  "dev.amterp.muster",
            trash: "~/.muster/bin/muster"

  zap trash: [
    "~/.muster",
    "~/Library/Preferences/dev.amterp.muster.plist",
    "~/Library/Saved Application State/dev.amterp.muster.savedState",
  ]

  caveats <<~EOS
    `muster` is now on your PATH and drives the running window:

      muster window
      muster pane new --down --run claude

    Muster keeps a second copy at ~/.muster/bin/muster pointing at whichever
    build is running. Either one drives the window a pane belongs to, so which
    your shell finds first only decides which build answers.

    Muster starts a session daemon that outlives the app on purpose, so quitting
    costs you nothing and your agents keep working. `brew uninstall --zap muster`
    is what stops them.

    The first launch may ask for permissions. They say Muster Daemon, which is
    the daemon that owns your panes, and the request came from a program running
    in one of them. Answering once covers every pane from then on, including
    after you quit and come back.
  EOS
end
