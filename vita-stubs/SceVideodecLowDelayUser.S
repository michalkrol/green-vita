.arch armv7a

.section .vitalink.fstubs.SceVideodecLowDelayUser,"ax",%progbits

	.align 4
	.global sceAvcdecSetLowDelayModeNongameapp_ld
	.type sceAvcdecSetLowDelayModeNongameapp_ld, %function
sceAvcdecSetLowDelayModeNongameapp_ld:
.if GEN_WEAK_EXPORTS
	.word 0x00000008
.else
	.word 0x00000000
.endif
	.word 0x6354EEFF
	.word 0xD57F82C1
	.align 4
@ sceVideodecSetConfig (SceVideodecUser 0x163C3727, NID 0x9B871779): not in
@ the SDK stubs. Kernel (3.65): codec 0x1001 + mode, passed to the codec
@ engine; mode 2 unlocks the low-delay flags (research, 0.5.44).
.section .vitalink.fstubs.SceVideodecUser,"ax",%progbits

	.align 4
	.global sceVideodecSetConfig_ld
	.type sceVideodecSetConfig_ld, %function
sceVideodecSetConfig_ld:
.if GEN_WEAK_EXPORTS
	.word 0x00000008
.else
	.word 0x00000000
.endif
	.word 0x163C3727
	.word 0x9B871779
	.align 4
