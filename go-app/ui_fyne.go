package main

import (
	"bytes"
	"encoding/json"
	"io"
	"net/http"
	"os/exec"
	"path/filepath"
	"syscall"
	"time"

	"fyne.io/fyne/v2"
	"fyne.io/fyne/v2/app"
	"fyne.io/fyne/v2/container"
	"fyne.io/fyne/v2/theme"
	"fyne.io/fyne/v2/widget"
)

func ctGet(u string) string {
	c := http.Client{Timeout: 8 * time.Second}
	r, err := c.Get(u)
	if err != nil {
		return "Error: " + err.Error()
	}
	defer r.Body.Close()
	b, _ := io.ReadAll(r.Body)
	var buf bytes.Buffer
	if json.Indent(&buf, b, "", "  ") == nil {
		return buf.String()
	}
	return string(b)
}

func runAppFyneGUI(apiURL string) {
	a := app.NewWithID("com.jmd.contacts")
	isDark := true
	a.Settings().SetTheme(theme.DarkTheme())
	w := a.NewWindow(appTitle + " — Native Go (Fyne)")
	w.Resize(fyne.NewSize(1080, 720))

	status := widget.NewLabel("Ready")
	themeBtn := widget.NewButton("Light Theme", nil)
	themeBtn.OnTapped = func() {
		isDark = !isDark
		if isDark {
			a.Settings().SetTheme(theme.DarkTheme())
			themeBtn.SetText("Light Theme")
		} else {
			a.Settings().SetTheme(theme.LightTheme())
			themeBtn.SetText("Dark Theme")
		}
	}
	header := container.NewBorder(nil, nil,
		widget.NewLabelWithStyle(appTitle, fyne.TextAlignLeading, fyne.TextStyle{Bold: true}),
		container.NewHBox(status, themeBtn),
	)

	dedupeOut := widget.NewMultiLineEntry()
	dedupeOut.Disable()
	runDedupe := func() { dedupeOut.SetText(ctGet(apiURL + "/api/dedupe")); status.SetText("Dedupe check complete") }
	dedupeTab := container.NewBorder(
		container.NewHBox(widget.NewButton("Run VCF / CSV Dedupe Scan", runDedupe)),
		nil, nil, nil, dedupeOut,
	)

	infoView := widget.NewMultiLineEntry()
	infoView.Disable()
	infoView.SetText(ctGet(apiURL + "/api/info"))
	srcTab := container.NewBorder(
		container.NewHBox(
			widget.NewButton("Open Folder", func() { cmd := exec.Command("explorer.exe", appDir); cmd.SysProcAttr = &syscall.SysProcAttr{CreationFlags: 0x08000000}; _ = cmd.Start() }),
			widget.NewButton("Extract Source", func() {
				if err := extractSource(filepath.Join(appDir, "extracted_source")); err != nil {
					status.SetText("Error: " + err.Error())
				} else {
					status.SetText("Source extracted")
				}
			}),
		),
		nil, nil, nil, infoView,
	)

	tabs := container.NewAppTabs(
		container.NewTabItem("Contacts Dedupe", dedupeTab),
		container.NewTabItem("Info & Source", srcTab),
	)
	tabs.SetTabLocation(container.TabLocationLeading)
	w.SetContent(container.NewBorder(header, nil, nil, nil, tabs))
	w.ShowAndRun()
}
