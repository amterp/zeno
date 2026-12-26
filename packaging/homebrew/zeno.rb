# Zeno's Homebrew cask, kept in github.com/amterp/zeno as packaging/homebrew/zeno.rb
# and copied to amterp/homebrew-tap by ./release promote, so change it there. The one
# in the tap names the stable release, and the one here the newest, which may be a nightly.
#
# It is kept with the app because a new bundle layout moves the `binary` path. The
# release script also reads it to tell which release is under way.
#
# One cask rather than a cask and a formula, because the app and the CLI are one
# artifact: `zeno-cli` is a file inside the bundle, built from the same commit
# and signed with the same signature, and a formula would have to download the
# app a second time to get at it.

cask "zeno" do
  version "0.40.0"
  # Still 0.39.2's checksum, until the notarized 0.40.0 build gives its own.
  sha256 "a2e528a01a0772b9e59990850484e77ed46e4f50c8b05105888941b5ec1521be"

  url "https://github.com/amterp/zeno/releases/download/v#{version}/Zeno-#{version}-arm64.zip"
  name "Zeno"
  desc "Native workspace for AI coding agents"
  homepage "https://github.com/amterp/zeno"

  livecheck do
    url :url
    strategy :github_latest
  end

  # Zeno upgrades itself from its app menu. With this, Homebrew goes by the version
  # of the app rather than of its own record, and leaves a newer one alone.
  auto_updates true

  # The version dependency checks the major release. Refuse older Tahoe versions
  # before Homebrew replaces an installed app.
  depends_on macos: :tahoe
  depends_on arch: :arm64

  if MacOS.full_version < "26.4"
    disable! date: "2026-12-03", because: "requires macOS 26.4 or newer"
  end

  # The app and the CLI arrive together, which is the whole reason this is a
  # cask. There is a second `zeno` on a Zeno user's PATH - the app keeps one
  # in ~/.zeno/bin pointing at whichever build is running - and the two do not
  # compete over anything that matters: both find the window through
  # $ZENO_SOCKET, so either drives the pane it is run in. Which of them a pane
  # finds first depends on the profile that shell loaded, and the only difference
  # it makes is which build answers.
  app "Zeno.app"
  binary "#{appdir}/Zeno.app/Contents/MacOS/zeno-cli", target: "zeno"

  # Homebrew matches every copy by bundle ID, including a checkout build.
  # The session daemon outlives the app so agents keep running.
  #
  # The link goes with an ordinary uninstall rather than waiting for `zap`,
  # because once the bundle is gone it points at nothing and the only thing that
  # would have repaired it is the app that just left. Trashed rather than
  # deleted, because brew runs every `delete:` through sudo, existing file or
  # not, and an upgrade is an uninstall: each one would ask for a password,
  # after the window it asks in has quit.
  uninstall quit:  "dev.amterp.zeno",
            trash: "~/.zeno/bin/zeno"

  zap trash: [
    "~/.zeno",
    "~/Library/Application Support/Zeno",
    "~/Library/Preferences/dev.amterp.zeno.plist",
    "~/Library/Saved Application State/dev.amterp.zeno.savedState",
  ]

  caveats <<~EOS
    To upgrade, choose Upgrade Zeno in the app menu or run `zeno upgrade`, which
    keep the old app so that you can go back to it. `brew upgrade` works too, and
    deletes the old app.

    `zeno` is now on your PATH and drives the running window:

      zeno window
      zeno pane new --down --run claude

    Zeno keeps a second copy at ~/.zeno/bin/zeno pointing at whichever
    build is running. Either one drives the window a pane belongs to, so which
    your shell finds first only decides which build answers.

    Zeno starts a session daemon that outlives the app on purpose, so quitting
    costs you nothing and your agents keep working. Uninstalling does not stop
    them either, with --zap or without. To stop them, quit Zeno and run this
    before you uninstall:

      kill $(lsof -t ~/.zeno/daemon/release.sock.lock)

    The first launch may ask for permissions. They say Zeno, and the request came
    from a program running in one of your panes. Answering once covers the panes you
    open from then on, including after you quit and come back. Panes opened under
    Zeno 0.38 or earlier say Zeno Daemon. `zeno docs limits` says when else one may.
  EOS
end
