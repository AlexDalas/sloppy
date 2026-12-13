# Sloppy CD Organiser: user guide

Sloppy CD Organiser copies your CDs to your computer as FLAC files, with the
album details, cover and lyrics filled in. It plays them, and it can send them
to a music server such as Navidrome. It runs on Windows and Linux.

## First start

The app asks three things: where your music folder is, how big the text should
be, and whether you have a music server. You can change any of them later in
**Settings**.

The music folder is where ripped albums go. If it already holds music, the app
shows that too.

## Rip a CD

![Ripping a CD](images/rip.png)

1. Put a CD in a drive and open **Rip a CD**. Every drive is listed on the
   left, so you can rip on several drives at once.
2. The app looks the CD up on MusicBrainz and shows the album. If it finds
   more than one edition, it asks which one you have. If the CD is not in any
   database, type the album's name and rip it anyway.
3. Press **Rip all tracks** (or tick only the tracks you want). Each track says
   how it went:
   - **Verified**: AccurateRip has the same copy from other people, so the
     copy is perfect.
   - **Verified (other pressing)**: AccurateRip didn't match it straight
     away, but the same copy is there for another pressing of the CD (made
     at a different factory or time), or in the CUETools database, a second
     list of other people's rips. The copy is perfect.
   - **Ripped, not checked**: neither list knows this CD, so nothing could
     compare it.
   - **Same on both reads**: the copy matches no one else's, but the app read
     it a second time, carefully, found no read errors and got exactly the
     same. When no track of the CD matches, your CD is most likely a pressing
     nobody has added yet, and the track is fine.
   - **Possible errors**: the copy does not match, and reading it again gave
     something different or found read errors. A track that read the same
     twice is asked about too when the CD's other tracks did match, as a
     scratch can read the same wrong way twice. The app asks what to do:
     - **Read again carefully**: wipe the CD from the middle outwards first.
       This always uses the most careful reading, whatever Settings says. If
       the track then reads the same twice, it is most likely fine.
     - **Keep as ripped**: the album is added now. If the CD was dirty or
       scratched, the track may have a click or a short gap.
4. When the rip is done, the album is filed in your music folder with its
   cover and lyrics, and the CD is ejected.

A rip that can't be filed yet (no internet, or MusicBrainz is busy) is kept
safe and listed under **Waiting for their album info**; it is added on its
own later. **Remove** deletes a kept rip after asking, for one you don't want
or one that says it is damaged: then put the CD in and rip it again.

The first time you use a drive, the app looks it up in AccurateRip's list of
drives, so that rips line up exactly. A drive that is not on the list is
measured on its first few CDs. Measuring takes a minute or two longer on each
of those CDs.

## Your music

![The album screen](images/album.png)

**Music** shows your albums, artists and songs. Click an album to open it,
then play it, shuffle it, or play from any song.

- **Change the details**: the pencil next to a song, or next to the album,
  changes names, years and other details. The changes are saved into the
  files.
- **Change the cover**: click the cover. Pick one of the covers found, press
  **Search by name** to look for another, or use a picture of your own.
- **Change the lyrics**: the lyrics button next to a song lists the lyrics
  found. Click one to read it, then press **Use these lyrics**. **Search by
  name** looks for others.

Click the playing song at the bottom to see its cover and lyrics in full
screen.

![Now playing](images/now-playing.png)
 The media keys on your keyboard work too.

## Send to your server

![Sending to the server](images/send.png)

Open **Send to server** and enter your server the first time:

- **Windows share (SMB)**: the server's address, the share, and a user and
  password. This is the best choice for an Unraid or Windows server.
- **SFTP**: the server's address, a user, and a key or password.
- **A folder**: a folder on this computer or a mapped drive.

![Setting up the server](images/server-setup.png)

The app checks that it can write there, then compares your music folder with
the server.

### Sending and downloading

There are two buttons, and each one makes one side the same as the other:

- **Send** makes the server the same as this computer. New and changed files
  are copied over. Files that are on the server but no longer on this computer
  (a renamed or deleted album, for example) are removed from the server.
- **Download music from server** makes this computer the same as the server,
  in the same way.

Sending and downloading carry music in any common format (FLAC, MP3, AAC,
Ogg, Opus and others), with its lyrics and covers. The **Music** screen only
shows FLAC for now, but music in other formats still gets copied.

Before anything is replaced or removed, the app says what will change and
waits for you to say yes.

![Download before you change anything](images/download-confirm.png)

If you use more than one computer, the habit is simple: **download when you
sit down, send when you are done**. If you forget, and another computer sent
changes since this one last downloaded, the app stops you before you send:

![Another computer sent changes](images/download-first.png)

- **Download first** (blue) brings those changes here. This is almost always
  the right choice.
- **Send anyway** replaces the other computer's changes with what is on this
  computer.

### The trash

Nothing is deleted when you send or download. Files that get replaced or
removed are moved into a hidden trash folder named `.sloppy-trash`, on the
server or in your music folder. Your music player and the app's library do
not show it.

![The trash after a send](images/trash.png)

After a send or download, the app says how much is in the trash. When you are
sure you do not need those files, press **Empty trash**. The app asks once
more before it deletes them, because that cannot be undone. Until then, you
can copy anything back out of the `.sloppy-trash` folder by hand.

## Settings

- **Music folder**: where your music is.
- **Appearance**: light or dark, and the text size.
- **Ripping**: eject when done, start ripping as soon as a CD is put in, fast
  or careful reading, and how often to try again on a scratch.
- **File names**: how albums and songs are named in the music folder.
- **Album info**, **Lyrics**: where details and lyrics come from.
- **Server**: the server, and a speed limit for sending.
- **Advanced**: your own copy of cyanrip or rclone, a detailed log, and
  **Rebuild library** if albums look wrong.

## When something goes wrong

Every problem message says what happened and offers one thing to do. If you
need help, press **Copy diagnostics** and paste the result into a new issue at
<https://github.com/AlexDalas/sloppy/issues>. The diagnostics never include
passwords.
