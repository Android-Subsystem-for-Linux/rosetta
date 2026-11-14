/*
 * MainActivity.kt —— rosetta 演示与控制台(Compose)
 *
 * 提供会话快捷入口、输出和退出码。
 */
package com.github.rosetta.app

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.viewModels
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AssistChip
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen

class MainActivity : ComponentActivity() {

    private val vm: MainViewModel by viewModels()

    override fun onCreate(savedInstanceState: Bundle?) {
        /* 须在 super.onCreate 之前安装；启动窗口随首帧绘制退出，不等待图标动画。 */
        installSplashScreen()
        super.onCreate(savedInstanceState)
        /* 类直 bind supervisor(同 app 内,无需任何权限)。 */
        vm.bindSupervisor()
        setContent {
            MaterialTheme {
                Surface(Modifier.fillMaxSize()) { ShimScreen(vm) }
            }
        }
    }

    @Composable
    private fun ShimScreen(vm: MainViewModel) {
        val ui by vm.ui.collectAsState()
        Column(
            Modifier
                .fillMaxSize()
                .verticalScroll(rememberScrollState())
                .padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text("rosetta 控制台", style = MaterialTheme.typography.headlineSmall)
            SessionCard(ui, vm)
            CommandCard(ui, vm)
            OutputCard(ui)
        }
    }

    @OptIn(ExperimentalLayoutApi::class)
    @Composable
    private fun SessionCard(ui: MainViewModel.UiState, vm: MainViewModel) {
        Card(Modifier.fillMaxWidth()) {
            Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("会话", style = MaterialTheme.typography.titleMedium)
                FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    val applets = listOf(
                        "uname" to listOf("uname", "-m"),
                        "id" to listOf("id"),
                        "echo" to listOf("echo", "hello from shim"),
                        "ls /etc" to listOf("ls", "/etc"),
                        "sh 嵌套" to listOf("sh", "-c", "echo nested && id"),
                    )
                    applets.forEach { (label, args) ->
                        AssistChip(
                            onClick = { vm.runApplet(args) },
                            label = { Text(label) },
                            enabled = !ui.running,
                        )
                    }
                }
                if (ui.running) {
                    LinearProgressIndicator(Modifier.fillMaxWidth())
                }
                ui.lastExit?.let {
                    Text("退出码:$it", style = MaterialTheme.typography.bodyMedium)
                }
            }
        }
    }

    @Composable
    private fun CommandCard(ui: MainViewModel.UiState, vm: MainViewModel) {
        var command by rememberSaveable { mutableStateOf("") }
        Card(Modifier.fillMaxWidth()) {
            Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("自定义命令", style = MaterialTheme.typography.titleMedium)
                OutlinedTextField(
                    value = command,
                    onValueChange = { command = it },
                    modifier = Modifier.fillMaxWidth(),
                    enabled = !ui.running,
                    singleLine = true,
                    placeholder = { Text("例如: ls -l /") },
                    textStyle = MaterialTheme.typography.bodyMedium.copy(
                        fontFamily = FontFamily.Monospace,
                    ),
                )
                Button(
                    onClick = { vm.runCommand(command) },
                    enabled = !ui.running && command.isNotBlank(),
                ) {
                    Text("运行")
                }
            }
        }
    }

    @Composable
    private fun OutputCard(ui: MainViewModel.UiState) {
        Card(Modifier.fillMaxWidth()) {
            Column(Modifier.padding(12.dp)) {
                Text("输出", style = MaterialTheme.typography.titleMedium)
                Spacer(Modifier.height(8.dp))
                SelectionContainer {
                    Text(
                        ui.output.ifEmpty { "(空)" },
                        fontFamily = FontFamily.Monospace,
                        style = MaterialTheme.typography.bodySmall,
                    )
                }
            }
        }
    }
}
